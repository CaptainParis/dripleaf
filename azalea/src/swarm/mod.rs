//! Swarms are a way to conveniently control many bots.
//!
//! See [`Swarm`] for more information.

mod builder;
mod chat;
mod events;
pub mod prelude;

use std::sync::{
    Arc,
    atomic::{self, AtomicBool},
};

use azalea_client::{account::Account, client_chat::ChatPacket, join::ConnectOpts};
use azalea_entity::LocalEntity;
use azalea_protocol::address::ResolvedAddr;
use bevy_app::{AppExit, PluginGroup, PluginGroupBuilder};
use bevy_ecs::prelude::*;
pub use builder::SwarmBuilder;

/// The [`AppExit`] code `start` returns with when the ECS runner panicked (its
/// task ended without sending an `AppExit`). The app is not resumed.
pub const ECS_RUNNER_PANICKED: u8 = 101;
use futures::future::BoxFuture;
use parking_lot::RwLock;
use tokio::sync::mpsc;
use tracing::{debug, error, warn};

use crate::{Client, JoinOpts, client_impl::StartClientOpts};

/// A swarm is a way to conveniently control many bots at once, while also
/// being able to control bots at an individual level when desired.
///
/// It can safely be cloned, so there should be no need to wrap them in a Mutex.
///
/// Swarms are created from [`SwarmBuilder`].
///
/// Clients can be added to the swarm later via [`Swarm::add`], and can be
/// removed with [`Client::disconnect`].
#[derive(Clone, Resource)]
pub struct Swarm {
    /// A way to directly access the ECS.
    ///
    /// This will not work if called within a system, as the ECS is already
    /// locked.
    #[doc(alias = "ecs_lock")] // former type name
    pub ecs: Arc<RwLock<World>>,

    // the address is public and mutable so plugins can change it
    pub address: Arc<RwLock<ResolvedAddr>>,

    /// This is used internally to make the client handler function work.
    pub(crate) bots_tx: mpsc::UnboundedSender<(Option<crate::Event>, Client)>,
    /// This is used internally to make the swarm handler function work.
    pub(crate) swarm_tx: mpsc::UnboundedSender<SwarmEvent>,
}

/// An event about something that doesn't have to do with a single bot.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum SwarmEvent {
    /// All the bots in the swarm have successfully joined the server.
    ///
    /// This is fired once: when every bot that the [`SwarmBuilder`] was given
    /// is in the world. A swarm that was built without accounts fires it when
    /// the bots that were added to it so far are all in the world.
    Login,
    /// The swarm was created.
    ///
    /// This is only fired once, and it's guaranteed to be the first event to
    /// fire.
    Init,
    /// This is fired every Minecraft tick (in the
    /// [`GameTick`](azalea_core::tick::GameTick) schedule).
    Tick,
    /// A bot got disconnected from the server.
    ///
    /// If you'd like to implement special auto-reconnect behavior beyond what's
    /// built-in, you can disable that with [`SwarmBuilder::reconnect_delay`]
    /// and then call [`Swarm::add_with_opts`] with the account and options
    /// from this event.
    ///
    /// [`SwarmBuilder::reconnect_delay`]: crate::swarm::SwarmBuilder::reconnect_after
    Disconnect(Box<Account>, Box<JoinOpts>),
    /// At least one bot received a chat message.
    Chat(ChatPacket),
}

pub type SwarmHandleFn<SS, Fut> = fn(Swarm, SwarmEvent, SS) -> Fut;
pub type BoxSwarmHandleFn<SS, R> =
    Box<dyn Fn(Swarm, SwarmEvent, SS) -> BoxFuture<'static, R> + Send + Sync>;

/// Make a bot [`Swarm`].
///
/// [`Swarm`]: struct.Swarm.html
///
/// # Examples
/// ```rust,no_run
/// use azalea::{prelude::*, swarm::prelude::*};
/// use std::time::Duration;
///
/// #[derive(Clone, Component, Default)]
/// struct State {}
///
/// #[derive(Clone, Default, Resource)]
/// struct SwarmState {}
///
/// #[tokio::main]
/// async fn main() -> AppExit {
///     let mut accounts = Vec::new();
///     let mut states = Vec::new();
///
///     for i in 0..10 {
///         accounts.push(Account::offline(&format!("bot{i}")));
///         states.push(State::default());
///     }
///
///     SwarmBuilder::new()
///         .add_accounts(accounts.clone())
///         .set_handler(handle)
///         .set_swarm_handler(swarm_handle)
///         .join_delay(Duration::from_millis(1000))
///         .start("localhost")
///         .await
/// }
///
/// async fn handle(bot: Client, event: Event, _state: State) -> eyre::Result<()> {
///     match &event {
///         _ => {}
///     }
///     Ok(())
/// }
///
/// async fn swarm_handle(
///     mut swarm: Swarm,
///     event: SwarmEvent,
///     _state: SwarmState,
/// ) -> eyre::Result<()> {
///     match &event {
///         SwarmEvent::Chat(m) => {
///             println!("{}", m.message().to_ansi());
///         }
///         _ => {}
///     }
///     Ok(())
/// }
impl Swarm {
    /// Add a new account to the swarm.
    ///
    /// You can remove it later by calling [`Client::disconnect`].
    ///
    /// This returns once the bot is in the ECS, before it has connected. A
    /// connection that fails is reported by the bot's events (and retried,
    /// with [`AutoReconnectPlugin`](crate::auto_reconnect::AutoReconnectPlugin)).
    pub async fn add<S: Component + Clone>(&self, account: &Account, state: S) -> Client {
        self.add_with_opts(account, state, &JoinOpts::default())
            .await
    }
    /// Add a new account to the swarm, using custom options.
    ///
    /// This is useful if you want bots in the same swarm to connect to
    /// different addresses. Usually you'll just want [`Self::add`] though.
    ///
    /// Like [`Self::add`], this returns once the bot is in the ECS. It can
    /// be called from any task of the runtime, inside a `LocalSet` or not.
    pub async fn add_with_opts<S: Component + Clone>(
        &self,
        account: &Account,
        state: S,
        join_opts: &JoinOpts,
    ) -> Client {
        debug!(
            "add_with_opts called for account {} with opts {join_opts:?}",
            account.username()
        );

        let mut address = self.address.read().clone();
        if let Some(custom_server_addr) = join_opts.custom_server_addr.clone() {
            address.server = custom_server_addr;
        }
        if let Some(custom_socket_addr) = join_opts.custom_socket_addr {
            address.socket = custom_socket_addr;
        }
        let server_proxy = join_opts.server_proxy.clone();
        let sessionserver_proxy = join_opts.sessionserver_proxy.clone();

        let (tx, rx) = mpsc::unbounded_channel();

        // The state is added before the bot's event sender, under the same
        // lock. A frame of the ECS between the two would send the bot's first
        // events while it had no state.
        let client = Client::start_client_with(
            StartClientOpts {
                ecs_lock: self.ecs.clone(),
                account: account.clone(),
                connect_opts: ConnectOpts {
                    address,
                    server_proxy,
                    sessionserver_proxy,
                },
                event_sender: Some(tx),
            },
            |ecs, entity| {
                insert_state(ecs, entity, state);
            },
        )
        .await;

        let cloned_bot = client.clone();
        let swarm_tx = self.swarm_tx.clone();
        let bots_tx = self.bots_tx.clone();

        let join_opts = join_opts.clone();
        // not `spawn_local`: this must work outside of a `LocalSet` too
        tokio::spawn(Self::event_copying_task(
            rx, swarm_tx, bots_tx, cloned_bot, join_opts,
        ));

        client
    }

    /// Copy the events from a client's receiver into bots_tx, until the bot is
    /// removed from the ECS.
    async fn event_copying_task(
        mut rx: mpsc::UnboundedReceiver<crate::Event>,
        swarm_tx: mpsc::UnboundedSender<SwarmEvent>,
        bots_tx: mpsc::UnboundedSender<(Option<crate::Event>, Client)>,
        bot: Client,
        join_opts: JoinOpts,
    ) {
        while let Some(event) = rx.recv().await {
            if rx.len() > 1_000 {
                static WARNED_1_000: AtomicBool = AtomicBool::new(false);
                if !WARNED_1_000.swap(true, atomic::Ordering::Relaxed) {
                    warn!(
                        "The client's Event channel has more than 1,000 items! If you don't need it, consider disabling the `packet-event` feature for `azalea`."
                    )
                }

                if rx.len() > 10_000 {
                    static WARNED_10_000: AtomicBool = AtomicBool::new(false);
                    if !WARNED_10_000.swap(true, atomic::Ordering::Relaxed) {
                        warn!("The client's Event channel has more than 10,000 items!!")
                    }

                    if rx.len() > 100_000 {
                        static WARNED_100_000: AtomicBool = AtomicBool::new(false);
                        if !WARNED_100_000.swap(true, atomic::Ordering::Relaxed) {
                            warn!("The client's Event channel has more than 100,000 items!!!")
                        }

                        if rx.len() > 1_000_000 {
                            static WARNED_1_000_000: AtomicBool = AtomicBool::new(false);
                            if !WARNED_1_000_000.swap(true, atomic::Ordering::Relaxed) {
                                warn!(
                                    "The client's Event channel has more than 1,000,000 items!!!! your code is almost certainly leaking memory"
                                )
                            }
                        }
                    }
                }
            }

            if let crate::Event::Disconnect(_) = event {
                debug!(
                    "Sending SwarmEvent::Disconnect due to receiving an Event::Disconnect from client {}",
                    bot.entity
                );
                // the ECS runner clears the world when the app exits, which
                // can happen in the same update as the disconnect (an app that
                // ends with its session), so the client may be gone already
                let account = bot.component::<Account>().map(|a| a.clone());
                match account {
                    Ok(account) => {
                        // the swarm may have ended too
                        let _ = swarm_tx.send(SwarmEvent::Disconnect(
                            Box::new(account),
                            Box::new(join_opts.clone()),
                        ));
                    }
                    Err(_) => debug!(
                        "client {} was gone before its disconnect was handled (the app exited)",
                        bot.entity
                    ),
                }
            }

            // we can't handle events here (since we can't copy the handler),
            // they're handled above in SwarmBuilder::start
            if let Err(e) = bots_tx.send((Some(event), bot.clone())) {
                error!(
                    "Error sending event to swarm, aborting event_copying_task for {}: {e}",
                    bot.entity
                );
                break;
            }
        }
        debug!(
            "client sender ended for {}, this won't trigger SwarmEvent::Disconnect unless the client already sent its own disconnect event",
            bot.entity
        );
    }

    /// Get an array of ECS [`Entity`]s for all [`LocalEntity`]s in our world.
    /// This will include clients that were disconnected without being removed
    /// from the ECS.
    ///
    /// [`LocalEntity`]: azalea_entity::LocalEntity
    pub fn client_entities(&self) -> Box<[Entity]> {
        let mut ecs = self.ecs.write();
        let mut query = ecs.query_filtered::<Entity, With<LocalEntity>>();
        query.iter(&ecs).collect::<Box<[Entity]>>()
    }

    /// End the entire swarm and return from [`SwarmBuilder::start`].
    ///
    /// You should typically avoid calling this if you intend on creating the
    /// swarm again, because creating an entirely new swarm can be a
    /// relatively expensive process.
    ///
    /// If you only want to change the server that the bots are connecting to,
    /// it may be better to call [`Swarm::add_with_opts`] with a different
    /// server address.
    ///
    /// This is also implemented on [`Client`] as [`Client::exit`].
    pub fn exit(&self) {
        self.ecs.write().write_message(AppExit::Success);
    }
}

impl IntoIterator for Swarm {
    type Item = Client;
    type IntoIter = std::vec::IntoIter<Self::Item>;

    /// Iterate over the bots in this swarm.
    ///
    /// ```rust,no_run
    /// # use azalea::{prelude::*, swarm::prelude::*};
    /// #[derive(Clone, Component)]
    /// # pub struct State;
    /// # fn example(swarm: Swarm) {
    /// for bot in swarm {
    ///     let state = bot.component::<State>();
    ///     // ...
    /// }
    /// # }
    /// ```
    fn into_iter(self) -> Self::IntoIter {
        let client_entities = self.client_entities();

        client_entities
            .into_iter()
            .map(|entity| Client::new(entity, self.ecs.clone()))
            .collect::<Box<[Client]>>()
            .into_iter()
    }
}

/// This plugin group will add all the default plugins necessary for swarms to
/// work.
pub struct DefaultSwarmPlugins;

impl PluginGroup for DefaultSwarmPlugins {
    fn build(self) -> PluginGroupBuilder {
        PluginGroupBuilder::start::<Self>()
            .add(chat::SwarmChatPlugin)
            .add(events::SwarmPlugin)
    }
}

/// A marker that can be used in place of a SwarmState in [`SwarmBuilder`].
///
/// You probably don't need to use this manually since the compiler will infer
/// it for you.
#[derive(Clone, Default, Resource)]
pub struct NoSwarmState;

/// Add the bot's state to its entity, unless the entity is gone already. That
/// happens when the join ended before the swarm took the lock again, because
/// the app exited and cleared its world (see `Client::start_client`).
fn insert_state<S: Component>(world: &mut World, entity: Entity, state: S) -> bool {
    match world.get_entity_mut(entity) {
        Ok(mut e) => {
            e.insert(state);
            true
        }
        Err(err) => {
            warn!(
                "client entity gone before its state was added (the join ended: app exited or world cleared): {err}"
            );
            false
        }
    }
}

#[cfg(test)]
impl Swarm {
    /// A swarm over an empty ECS, with the receivers that
    /// [`SwarmBuilder::start`] would keep for its handler tasks.
    #[allow(clippy::type_complexity)]
    pub(crate) fn for_tests() -> (
        Self,
        mpsc::UnboundedReceiver<SwarmEvent>,
        mpsc::UnboundedReceiver<(Option<crate::Event>, Client)>,
    ) {
        let (bots_tx, bots_rx) = mpsc::unbounded_channel();
        let (swarm_tx, swarm_rx) = mpsc::unbounded_channel();
        let swarm = Swarm {
            ecs: Arc::new(RwLock::new(World::new())),
            address: Arc::new(RwLock::new(ResolvedAddr {
                server: "localhost:25565".try_into().unwrap(),
                socket: "127.0.0.1:1".parse().unwrap(),
            })),
            bots_tx,
            swarm_tx,
        };
        (swarm, swarm_rx, bots_rx)
    }
}

#[cfg(test)]
mod insert_state_tests {
    use super::*;

    #[derive(Component)]
    struct St;

    #[test]
    fn state_for_an_entity_already_gone_is_skipped_not_a_panic() {
        let mut world = World::new();
        let live = world.spawn_empty().id();
        assert!(insert_state(&mut world, live, St));
        assert!(world.get::<St>(live).is_some());
        let gone = world.spawn_empty().id();
        world.despawn(gone);
        assert!(!insert_state(&mut world, gone, St));
    }
}

#[cfg(test)]
mod add_tests {
    use azalea_client::join::StartJoinServerEvent;
    use bevy_ecs::message::Messages;

    use super::*;

    /// `add_with_opts` used `spawn_local`, which panics outside of a
    /// `LocalSet`. A plain `#[tokio::test]` has none.
    #[tokio::test]
    async fn add_works_outside_a_local_set() {
        #[derive(Clone, Component)]
        struct St;

        let (swarm, _swarm_rx, _bots_rx) = Swarm::for_tests();
        swarm
            .ecs
            .write()
            .init_resource::<Messages<StartJoinServerEvent>>();
        let account = Account::offline("Bot");

        // answers the join like the ECS would
        let ecs = swarm.ecs.clone();
        let answer = async move {
            loop {
                let events = ecs
                    .write()
                    .resource_mut::<Messages<StartJoinServerEvent>>()
                    .drain()
                    .collect::<Vec<_>>();
                if let Some(event) = events.into_iter().next() {
                    let entity = ecs.write().spawn_empty().id();
                    let _ = event.start_join_callback_tx.unwrap().send(entity);
                    return entity;
                }
                tokio::task::yield_now().await;
            }
        };
        let (client, entity) = tokio::join!(swarm.add(&account, St), answer);
        assert_eq!(client.entity, entity);
        assert!(swarm.ecs.read().get::<St>(entity).is_some());
    }
}

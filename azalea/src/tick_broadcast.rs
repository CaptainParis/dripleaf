use azalea_core::tick::GameTick;
use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use derive_more::Deref;
use tokio::sync::broadcast;

use crate::Client;

/// How many ticks or updates a receiver may fall behind before it starts
/// missing them (see [`recv_missed`]). A task that's busy for a few seconds
/// still sees every tick, and a receiver that has no consumer costs only this
/// many unit values.
const BROADCAST_CAPACITY: usize = 64;

/// A plugin that makes the [`UpdateBroadcast`] and [`TickBroadcast`] resources
/// available.
pub struct TickBroadcastPlugin;
impl Plugin for TickBroadcastPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(TickBroadcast(broadcast::channel(BROADCAST_CAPACITY).0))
            .insert_resource(UpdateBroadcast(broadcast::channel(BROADCAST_CAPACITY).0))
            .add_systems(
                GameTick,
                send_tick_broadcast.after(azalea_client::tick_counter::increment_counter),
            )
            .add_systems(Update, send_update_broadcast);
    }
}

/// A resource that contains a [`broadcast::Sender`] that will be sent every
/// Minecraft tick (see [`GameTick`]).
///
/// Also see [`Client::wait_ticks`] and [`Client::get_tick_broadcaster`].
///
/// ```
/// use azalea::tick_broadcast::TickBroadcast;
/// async fn example(tick_broadcast: &TickBroadcast) {
///     let mut receiver = tick_broadcast.subscribe();
///
///     while receiver.recv().await.is_ok() {
///         // do something
///     }
/// }
/// ```
#[derive(Deref, Resource)]
pub struct TickBroadcast(pub(crate) broadcast::Sender<()>);

/// A resource that contains a [`broadcast::Sender`] that will be sent every
/// Azalea ECS `Update`.
///
/// Also see [`TickBroadcast`].
#[derive(Deref, Resource)]
pub struct UpdateBroadcast(pub(crate) broadcast::Sender<()>);

/// Wait for the next message on a [`TickBroadcast`] or [`UpdateBroadcast`]
/// receiver and return how many ticks (or updates) passed since the last call:
/// 1 normally, or `n` if the receiver lagged and missed `n` of them.
///
/// Returns `None` once the broadcast is closed (the ECS is gone). This is the
/// one place that decides what `Lagged` and `Closed` mean for the waiters.
pub(crate) async fn recv_missed(receiver: &mut broadcast::Receiver<()>) -> Option<usize> {
    match receiver.recv().await {
        Ok(()) => Some(1),
        // the missed messages were real ticks, and the next `recv` still
        // returns the oldest one that was kept
        Err(broadcast::error::RecvError::Lagged(missed)) => {
            Some(usize::try_from(missed).unwrap_or(usize::MAX))
        }
        Err(broadcast::error::RecvError::Closed) => None,
    }
}

pub fn send_tick_broadcast(tick_broadcast: ResMut<TickBroadcast>) {
    let _ = tick_broadcast.0.send(());
}
pub fn send_update_broadcast(update_broadcast: ResMut<UpdateBroadcast>) {
    let _ = update_broadcast.0.send(());
}

impl Client {
    /// Returns a Receiver that receives a message every game tick.
    ///
    /// This is useful if you want to efficiently loop until a certain condition
    /// is met.
    ///
    /// ```
    /// # use azalea::prelude::*;
    /// # use azalea::container::WaitingForInventoryOpen;
    /// # async fn example(bot: &mut azalea::Client) {
    /// let mut ticks = bot.get_tick_broadcaster();
    /// while ticks.recv().await.is_ok() {
    ///     let ecs = bot.ecs.read();
    ///     if ecs.get::<WaitingForInventoryOpen>(bot.entity).is_none() {
    ///         break;
    ///     }
    /// }
    /// # }
    /// ```
    pub fn get_tick_broadcaster(&self) -> tokio::sync::broadcast::Receiver<()> {
        let ecs = self.ecs.read();
        let tick_broadcast = ecs.resource::<TickBroadcast>();
        tick_broadcast.subscribe()
    }

    /// Returns a Receiver that receives a message every ECS Update.
    ///
    /// ECS Updates happen at least at the frequency of game ticks, usually
    /// faster.
    ///
    /// This is useful if you're sending an ECS event and want to make sure it's
    /// been handled before continuing.
    pub fn get_update_broadcaster(&self) -> tokio::sync::broadcast::Receiver<()> {
        let ecs = self.ecs.read();
        let update_broadcast = ecs.resource::<UpdateBroadcast>();
        update_broadcast.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use bevy_ecs::world::World;
    use parking_lot::RwLock;

    use super::*;

    #[tokio::test]
    async fn recv_missed_counts_lagged_and_stops_when_closed() {
        let (tx, mut rx) = broadcast::channel(2);
        for _ in 0..5 {
            tx.send(()).unwrap();
        }
        // 3 of the 5 were dropped
        assert_eq!(recv_missed(&mut rx).await, Some(3));
        assert_eq!(recv_missed(&mut rx).await, Some(1));
        assert_eq!(recv_missed(&mut rx).await, Some(1));
        drop(tx);
        assert_eq!(recv_missed(&mut rx).await, None);
    }

    #[test]
    fn the_plugin_buffers_more_than_one_tick() {
        let mut app = App::new();
        app.add_plugins(TickBroadcastPlugin);
        let mut rx = app.world().resource::<TickBroadcast>().subscribe();
        let tx = (**app.world().resource::<TickBroadcast>()).clone();
        for _ in 0..10 {
            tx.send(()).unwrap();
        }
        // none were missed
        for _ in 0..10 {
            assert!(rx.try_recv().is_ok());
        }
    }

    fn client_with_broadcasts() -> (Client, broadcast::Sender<()>, broadcast::Sender<()>) {
        let mut world = World::new();
        let ticks = broadcast::channel(BROADCAST_CAPACITY).0;
        let updates = broadcast::channel(BROADCAST_CAPACITY).0;
        world.insert_resource(TickBroadcast(ticks.clone()));
        world.insert_resource(UpdateBroadcast(updates.clone()));
        let entity = world.spawn_empty().id();
        (
            Client::new(entity, Arc::new(RwLock::new(world))),
            ticks,
            updates,
        )
    }

    async fn settle() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn wait_ticks_counts_the_ticks_a_lagged_receiver_missed() {
        let (client, ticks, _updates) = client_with_broadcasts();
        let wait = client.wait_ticks(100);
        let send = async {
            settle().await;
            // far more than the capacity, so the receiver lags
            for _ in 0..200 {
                ticks.send(()).unwrap();
            }
        };
        let both = async { tokio::join!(wait, send) };
        tokio::time::timeout(Duration::from_secs(5), both)
            .await
            .expect("wait_ticks must count missed ticks");
    }

    #[tokio::test]
    async fn wait_ticks_returns_when_the_broadcast_closes() {
        let (client, ticks, _updates) = client_with_broadcasts();
        let close = async {
            settle().await;
            // the resource held the last other sender
            drop(ticks);
            client.ecs.write().remove_resource::<TickBroadcast>();
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(client.wait_ticks(5), close)
        })
        .await
        .expect("a closed broadcast ends the wait");
    }

    /// `mine` queues an event, and only an update turns it into `Mining` or
    /// `MiningQueued`. It must not read the bot as done before that.
    #[tokio::test]
    async fn mine_waits_for_the_update_that_registers_the_mine() {
        use std::sync::atomic::{AtomicBool, Ordering};

        use azalea_client::mining::{MiningQueued, StartMiningBlockEvent};
        use azalea_core::{direction::Direction, position::BlockPos};
        use bevy_ecs::message::Messages;

        let (client, ticks, updates) = client_with_broadcasts();
        client
            .ecs
            .write()
            .init_resource::<Messages<StartMiningBlockEvent>>();
        let done = AtomicBool::new(false);
        let mine = async {
            client.mine(BlockPos::new(0, 0, 0)).await;
            done.store(true, Ordering::SeqCst);
        };
        let driver = async {
            settle().await;
            // a tick with no update in between: the mine isn't registered yet
            // (no one listens to ticks yet, so this may have no receiver)
            let _ = ticks.send(());
            settle().await;
            assert!(!done.load(Ordering::SeqCst), "returned before any update");

            // the update registers the mine
            client
                .ecs
                .write()
                .entity_mut(client.entity)
                .insert(MiningQueued {
                    position: BlockPos::new(0, 0, 0),
                    direction: Direction::Down,
                    force: true,
                });
            updates.send(()).unwrap();
            settle().await;
            ticks.send(()).unwrap();
            settle().await;
            assert!(!done.load(Ordering::SeqCst), "returned while mining");

            client
                .ecs
                .write()
                .entity_mut(client.entity)
                .remove::<MiningQueued>();
            ticks.send(()).unwrap();
            settle().await;
            assert!(done.load(Ordering::SeqCst));
        };
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(mine, driver) })
            .await
            .expect("mine returns once the mine is over");
    }
}

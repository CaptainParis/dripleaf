use std::sync::Arc;

use azalea_entity::{LocalEntity, indexing::EntityUuidIndex};
use azalea_protocol::{
    address::ResolvedAddr,
    common::client_information::ClientInformation,
    connect::{Connection, ConnectionError, Proxy},
    packets::{
        ClientIntention, ConnectionProtocol, PROTOCOL_VERSION,
        handshake::ServerboundIntention,
        login::{ClientboundLoginPacket, ServerboundHello, ServerboundLoginPacket},
    },
};
use azalea_world::World;
use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use bevy_tasks::{Task, futures_lite::future};
use parking_lot::RwLock;
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::{
    LocalPlayerBundle,
    account::Account,
    connection::RawConnection,
    local_player::WorldHolder,
    packet::login::{InLoginState, SendLoginPacketEvent},
};

/// A plugin that allows bots to join servers.
pub struct JoinPlugin;
impl Plugin for JoinPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<StartJoinServerEvent>()
            .add_message::<ConnectionFailedEvent>()
            .add_systems(
                Update,
                (
                    handle_start_join_server_event.before(super::login::poll_auth_task),
                    poll_create_connection_task,
                )
                    .chain(),
            );
    }
}

/// An event to make a client join the server and be added to our swarm.
///
/// This won't do anything if a client with the Account UUID is already
/// connected to the server.
#[derive(Debug, Message)]
pub struct StartJoinServerEvent {
    pub account: Account,
    pub connect_opts: ConnectOpts,

    // this is mpsc instead of oneshot so it can be cloned (since it's sent in
    // an event)
    pub start_join_callback_tx: Option<mpsc::UnboundedSender<Entity>>,
}

/// Options for how the connection to the server will be made.
///
/// These are persisted on reconnects. This is inserted as a component on
/// clients to make auto-reconnecting work.
#[derive(Clone, Component, Debug)]
pub struct ConnectOpts {
    pub address: ResolvedAddr,
    /// The SOCKS5 proxy used for connecting to the Minecraft server.
    pub server_proxy: Option<Proxy>,
    /// The SOCKS5 proxy that will be used when authenticating our server join
    /// with Mojang.
    ///
    /// This should typically be either the same as [`Self::server_proxy`], or
    /// `None`.
    ///
    /// This is useful to set if a server has `prevent-proxy-connections`
    /// enabled.
    pub sessionserver_proxy: Option<Proxy>,
}

/// An event that's sent when creating the TCP connection and sending the first
/// packet fails.
///
/// This isn't sent if we're kicked later, see [`DisconnectEvent`].
///
/// [`DisconnectEvent`]: crate::disconnect::DisconnectEvent
#[derive(Message)]
pub struct ConnectionFailedEvent {
    pub entity: Entity,
    // wrap it in Arc so it can be cloned
    pub error: Arc<ConnectionError>,
}

pub fn handle_start_join_server_event(
    mut commands: Commands,
    mut events: MessageReader<StartJoinServerEvent>,
    mut entity_uuid_index: ResMut<EntityUuidIndex>,
    connection_query: Query<&RawConnection>,
) {
    for event in events.read() {
        let uuid = event.account.uuid();
        let entity = if let Some(entity) = entity_uuid_index.get(&uuid) {
            debug!("Reusing entity {entity:?} for client");

            // check if it's already connected
            if let Ok(conn) = connection_query.get(entity)
                && conn.is_alive()
            {
                if let Some(start_join_callback_tx) = &event.start_join_callback_tx {
                    warn!(
                        "Received StartJoinServerEvent for {entity:?} but it's already connected. Ignoring the event but replying with Ok."
                    );
                    let _ = start_join_callback_tx.send(entity);
                } else {
                    warn!(
                        "Received StartJoinServerEvent for {entity:?} but it's already connected. Ignoring the event."
                    );
                }
                // only this event is ignored: the rest of the batch (the
                // swarm's other bots) still joins this frame
                continue;
            }

            entity
        } else {
            let entity = commands.spawn_empty().id();
            debug!("Created new entity {entity:?} for client");
            // add to the uuid index
            entity_uuid_index.insert(uuid, entity);
            entity
        };

        if let Some(start_join_callback) = &event.start_join_callback_tx {
            let _ = start_join_callback.send(entity);
        }

        let mut entity_mut = commands.entity(entity);

        entity_mut.insert((
            // add the Account to the entity now so plugins can access it
            // earlier
            event.account.to_owned(),
            // localentity is always present for our clients, even if we're not
            // actually logged in
            LocalEntity,
            // this is inserted early so the user can always access and modify
            // it
            ClientInformation::default(),
            // ConnectOpts is inserted as a component here
            event.connect_opts.clone(),
            // we don't insert InLoginState until we actually create the connection. note that
            // there's no InHandshakeState component since we switch off of the handshake state
            // immediately when the connection is created
        ));

        let connect_opts = event.connect_opts.clone();
        let task = crate::task_pool::owner::spawn_io(async_compat::Compat::new(
            create_conn_and_send_intention_packet(connect_opts),
        ));

        entity_mut.insert(CreateConnectionTask(task));
    }
}

async fn create_conn_and_send_intention_packet(
    opts: ConnectOpts,
) -> Result<LoginConn, ConnectionError> {
    let cap = crate::task_pool::owner::CONNECT_CAP;
    tokio::time::timeout(cap, connect_and_send_intention_packet(opts))
        .await
        .unwrap_or_else(|_| {
            Err(ConnectionError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("connecting took longer than {cap:?}"),
            )))
        })
}

async fn connect_and_send_intention_packet(
    opts: ConnectOpts,
) -> Result<LoginConn, ConnectionError> {
    let mut conn = if let Some(proxy) = opts.server_proxy {
        Connection::new_with_proxy(&opts.address.socket, proxy).await?
    } else {
        Connection::new(&opts.address.socket).await?
    };

    conn.write(ServerboundIntention {
        protocol_version: PROTOCOL_VERSION,
        hostname: opts.address.server.host.clone(),
        port: opts.address.server.port,
        intention: ClientIntention::Login,
    })
    .await?;

    let conn = conn.login();

    Ok(conn)
}

type LoginConn = Connection<ClientboundLoginPacket, ServerboundLoginPacket>;

#[derive(Component)]
pub struct CreateConnectionTask(pub Task<Result<LoginConn, ConnectionError>>);

pub fn poll_create_connection_task(
    mut commands: Commands,
    mut query: Query<(Entity, &mut CreateConnectionTask, &Account)>,
    mut connection_failed_events: MessageWriter<ConnectionFailedEvent>,
    frame_wake: Option<Res<crate::FrameWake>>,
) {
    for (entity, mut task, account) in query.iter_mut() {
        if let Some(poll_res) = future::block_on(future::poll_once(&mut task.0)) {
            let mut entity_mut = commands.entity(entity);
            entity_mut.remove::<CreateConnectionTask>();
            let conn = match poll_res {
                Ok(conn) => conn,
                Err(error) => {
                    warn!("failed to create connection: {error}");
                    connection_failed_events.write(ConnectionFailedEvent {
                        entity,
                        error: Arc::new(error),
                    });
                    // the other bots' finished connections are still taken
                    // this frame
                    continue;
                }
            };

            let (read_conn, write_conn) = conn.into_split();
            let (read_conn, write_conn) = (read_conn.raw, write_conn.raw);
            if let Some(socket) = &read_conn.socket {
                entity_mut.insert(crate::connection::ConnectionSocket(socket.clone()));
            }

            let world = World::default();
            let world_holder = WorldHolder::new(
                entity,
                // default to an empty world, it'll be set correctly later when
                // we get the login packet
                Arc::new(RwLock::new(world)),
            );

            let raw_connection =
                RawConnection::new(read_conn, write_conn, ConnectionProtocol::Login);
            if let Some(wake) = &frame_wake {
                raw_connection.set_frame_wake((**wake).clone());
            }
            entity_mut.insert((
                // these stay when we switch to the game state
                LocalPlayerBundle {
                    raw_connection,
                    world_holder,
                    metadata: azalea_entity::metadata::PlayerMetadataBundle::default(),
                },
                InLoginState,
            ));
            // attach hook: counted in the new (empty) world at once
            commands.queue(move |ecs: &mut bevy_ecs::world::World| {
                crate::attach_hooks::reconcile_one(ecs, entity)
            });

            commands.trigger(SendLoginPacketEvent::new(
                entity,
                ServerboundHello {
                    name: account.username().to_owned(),
                    profile_id: account.uuid(),
                },
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use azalea_protocol::address::ServerAddr;
    use bevy_ecs::system::SystemState;
    use bevy_tasks::{IoTaskPool, TaskPoolBuilder};

    use super::*;

    fn init_io_pool() {
        IoTaskPool::get_or_init(|| TaskPoolBuilder::new().num_threads(1).build());
    }

    /// Wait for the connection tasks, running them as the app's `Last`
    /// schedule would: without bevy's `multi_threaded` feature the IO pool
    /// has no threads, and a task woken by its socket only continues when
    /// the thread that spawned it ticks the pool.
    fn wait_until(mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        loop {
            IoTaskPool::get().with_local_executor(|executor| while executor.try_tick() {});
            if done() {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "tasks never ended"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// An address nothing listens on, so a connection task ends quickly.
    fn connect_opts() -> ConnectOpts {
        ConnectOpts {
            address: ResolvedAddr {
                server: ServerAddr {
                    host: "localhost".to_owned(),
                    port: 1,
                },
                socket: "127.0.0.1:1".parse().unwrap(),
            },
            server_proxy: None,
            sessionserver_proxy: None,
        }
    }

    /// One join event for an account that is already connected used to end
    /// the system, so the events behind it (the swarm's other bots) waited
    /// for a later frame.
    #[test]
    fn an_already_connected_account_does_not_stop_the_batch() {
        init_io_pool();
        let mut app = App::new();
        app.add_message::<StartJoinServerEvent>()
            .init_resource::<EntityUuidIndex>()
            .add_systems(Update, handle_start_join_server_event);

        let connected_account = Account::offline("connected");
        let new_account = Account::offline("joining");
        let connected = app
            .world_mut()
            .spawn(RawConnection::new_networkless(ConnectionProtocol::Game))
            .id();
        app.world_mut()
            .resource_mut::<EntityUuidIndex>()
            .insert(connected_account.uuid(), connected);

        let (tx, mut rx) = mpsc::unbounded_channel();
        for account in [connected_account, new_account] {
            app.world_mut().write_message(StartJoinServerEvent {
                account,
                connect_opts: connect_opts(),
                start_join_callback_tx: Some(tx.clone()),
            });
        }
        app.update();

        assert_eq!(rx.try_recv().ok(), Some(connected));
        let joining = rx
            .try_recv()
            .expect("the event after the ignored one is handled in the same frame");
        assert_ne!(joining, connected);
        assert!(app.world().get::<CreateConnectionTask>(connected).is_none());
        let task = app
            .world()
            .get::<CreateConnectionTask>(joining)
            .expect("the new account's connection is started");
        // Let the refused connect end before the app (and this thread) goes:
        // a connect that is still pending would be dropped with the thread's
        // locals, after tokio's.
        wait_until(|| task.0.is_finished());
    }

    /// One failed connection used to end the system, so the other bots'
    /// finished connection tasks were only taken a frame later each.
    #[test]
    fn a_failed_connection_does_not_delay_the_others() {
        init_io_pool();
        let mut app = App::new();
        app.add_message::<ConnectionFailedEvent>()
            .add_systems(Update, poll_create_connection_task);

        let bots: Vec<Entity> = ["a", "b", "c"]
            .into_iter()
            .map(|name| {
                let task = crate::task_pool::owner::spawn_io(async {
                    Err::<LoginConn, _>(ConnectionError::Io(std::io::Error::other("refused")))
                });
                app.world_mut()
                    .spawn((CreateConnectionTask(task), Account::offline(name)))
                    .id()
            })
            .collect();
        wait_until(|| {
            bots.iter().all(|&bot| {
                app.world()
                    .get::<CreateConnectionTask>(bot)
                    .is_some_and(|task| task.0.is_finished())
            })
        });

        app.update();

        let mut state =
            SystemState::<ResMut<Messages<ConnectionFailedEvent>>>::new(app.world_mut());
        let mut failed = state.get_mut(app.world_mut()).unwrap();
        let mut failed: Vec<Entity> = failed.drain().map(|e| e.entity).collect();
        failed.sort();
        let mut want = bots.clone();
        want.sort();
        assert_eq!(failed, want, "every failure is reported in one frame");
        for bot in bots {
            assert!(app.world().get::<CreateConnectionTask>(bot).is_none());
        }
    }
}

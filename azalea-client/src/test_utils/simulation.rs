use std::{any, collections::VecDeque, fmt::Debug, sync::Arc};

use azalea_auth::game_profile::GameProfile;
use azalea_block::BlockState;
use azalea_buf::AzBuf;
use azalea_core::{
    delta::QuantizedVelocity,
    entity_id::MinecraftEntityId,
    game_type::{GameMode, OptionalGameType},
    position::{BlockPos, ChunkPos, Vec3},
    tick::GameTick,
};
use azalea_entity::metadata::PlayerMetadataBundle;
use azalea_protocol::{
    common::client_information::ClientInformation,
    packets::{
        ConnectionProtocol, Packet, ProtocolPacket,
        common::CommonPlayerSpawnInfo,
        config::{ClientboundFinishConfiguration, ClientboundRegistryData},
        game::{
            ClientboundAddEntity, ClientboundLevelChunkWithLight, ClientboundLogin,
            ClientboundRespawn, ServerboundGamePacket,
            c_level_chunk_with_light::ClientboundLevelChunkPacketData,
            c_light_update::ClientboundLightUpdatePacketData,
        },
    },
};
use azalea_registry::{
    DataRegistry,
    builtin::EntityKind,
    data::{Biome, DimensionKind},
    identifier::Identifier,
};
use azalea_world::{Chunk, Section, World, palette::PalettedContainer};
use bevy_app::App;
use bevy_ecs::{
    component::Mutable,
    prelude::*,
    query::{QueryData, QueryItem},
    schedule::SingleThreadedExecutor,
};
use parking_lot::{Mutex, RwLock};
use simdnbt::owned::{NbtCompound, NbtTag};
use uuid::Uuid;

use crate::{
    InConfigState, LocalPlayerBundle, connection::RawConnection, disconnect::DisconnectEvent,
    local_player::WorldHolder, packet::game::SendGamePacketEvent, player::GameProfileComponent,
};

/// A way to simulate a client in a server, used for some internal tests.
pub struct Simulation {
    pub app: App,
    pub entity: Entity,

    // the runtime needs to be kept around for the tasks to be considered alive
    pub rt: tokio::runtime::Runtime,
}

impl Simulation {
    pub fn new(conn_protocol: ConnectionProtocol) -> Self {
        let app = create_simulation_app();
        // unused since we'll trigger ticks ourselves
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut simulation = Self {
            app,
            entity: Entity::PLACEHOLDER,
            rt,
        };
        simulation.start_client(conn_protocol);
        simulation
    }

    /// Start again with a fresh client in `conn_protocol`, keeping the app
    /// (its plugins, schedules and cached system states) and the runtime.
    ///
    /// Every client and game entity is despawned and the resources that hold
    /// session state (worlds, the uuid index, the tab list) are reset, so the
    /// new client starts as one from [`Self::new`] would. For callers that run
    /// many short simulations in one process (fuzz targets): building the app
    /// and its runtime costs much more than one short simulation.
    pub fn reset(&mut self, conn_protocol: ConnectionProtocol) {
        let world = self.app.world_mut();
        let mut query = world.query_filtered::<Entity, Or<(
            With<RawConnection>,
            With<MinecraftEntityId>,
            With<azalea_entity::LoadedBy>,
            With<azalea_entity::LocalEntity>,
        )>>();
        let entities: Vec<Entity> = query.iter(world).collect();
        for e in entities {
            world.despawn(e);
        }
        world.insert_resource(azalea_world::Worlds::default());
        world.insert_resource(azalea_entity::indexing::EntityUuidIndex::default());
        world.insert_resource(crate::local_player::TabListResource::default());
        // let the messages about the old entities go by
        tick_app(&mut self.app);
        tick_app(&mut self.app);
        self.start_client(conn_protocol);
    }

    fn start_client(&mut self, conn_protocol: ConnectionProtocol) {
        self.start_client_as(conn_protocol, Uuid::from_u128(1234), "azalea");
    }

    /// Another client in the same app and `Worlds` (as in a swarm: worlds
    /// of the same name are shared), in the game state as [`Self::new`]'s
    /// with `ConnectionProtocol::Game`, not logged in yet. [`Self::entity`]
    /// stays the first client; [`Self::receive_packet_for`] feeds this one.
    pub fn add_client(&mut self, uuid: u128, name: &str) -> Entity {
        let first = self.entity;
        self.start_client_as(ConnectionProtocol::Game, Uuid::from_u128(uuid), name);
        let added = self.entity;
        self.entity = first;
        added
    }

    /// [`Self::receive_packet`] for another client of this app.
    pub fn receive_packet_for<P: ProtocolPacket + Debug>(
        &mut self,
        entity: Entity,
        packet: impl Packet<P>,
    ) {
        let buf = azalea_protocol::write::serialize_packet(&packet.into_variant()).unwrap();
        self.app
            .world_mut()
            .get_mut::<RawConnection>(entity)
            .unwrap()
            .injected_clientbound_packets
            .push(buf);
    }

    /// A new session for the client after a disconnect, as a reconnect's
    /// join gives it (a fresh connection and an empty world, then
    /// configuration), into the game state, not logged in yet. The client
    /// entity and the components a disconnect leaves stay.
    pub fn reconnect(&mut self) {
        let entity = self.entity;
        let player = create_local_player_bundle(entity, ConnectionProtocol::Configuration);
        self.app.world_mut().entity_mut(entity).insert(player);
        // as join does right after inserting the WorldHolder
        crate::attach_hooks::reconcile_one(self.app.world_mut(), entity);
        tick_app(&mut self.app);
        self.app
            .world_mut()
            .entity_mut(entity)
            .insert(InConfigState);
        tick_app(&mut self.app);
        self.finish_configuration();
    }

    fn finish_configuration(&mut self) {
        self.receive_packet(ClientboundRegistryData {
            registry_id: Identifier::new("minecraft:dimension_type"),
            entries: vec![(
                Identifier::new("minecraft:overworld"),
                Some(NbtCompound::from_values(vec![
                    ("height".into(), NbtTag::Int(384)),
                    ("logical_height".into(), NbtTag::Int(384)),
                    ("min_y".into(), NbtTag::Int(-64)),
                ])),
            )]
            .into_iter()
            .collect(),
        });
        self.receive_packet(ClientboundFinishConfiguration);
        self.tick();
    }

    fn start_client_as(&mut self, conn_protocol: ConnectionProtocol, uuid: Uuid, name: &str) {
        let app = &mut self.app;
        let mut entity = app.world_mut().spawn_empty();
        let player = create_local_player_bundle(entity.id(), ConnectionProtocol::Configuration);
        entity.insert((player, ClientInformation::default()));

        let entity = entity.id();

        tick_app(app);

        // start in the config state
        app.world_mut().entity_mut(entity).insert((
            InConfigState,
            GameProfileComponent(GameProfile::new(uuid, name.to_owned())),
        ));
        tick_app(app);

        self.entity = entity;
        let simulation = self;

        #[allow(clippy::single_match)]
        match conn_protocol {
            ConnectionProtocol::Configuration => {}
            ConnectionProtocol::Game => simulation.finish_configuration(),
            _ => unimplemented!("unsupported ConnectionProtocol {conn_protocol:?}"),
        }
    }

    pub fn receive_packet<P: ProtocolPacket + Debug>(&mut self, packet: impl Packet<P>) {
        let buf = azalea_protocol::write::serialize_packet(&packet.into_variant()).unwrap();
        self.with_component_mut::<RawConnection>(|raw_conn| {
            raw_conn.injected_clientbound_packets.push(buf);
        });
    }
    /// Inject raw packet bytes (id and body), for example a corrupted packet.
    pub fn receive_raw_packet(&mut self, raw: impl Into<Box<[u8]>>) {
        let raw = raw.into();
        self.with_component_mut::<RawConnection>(|raw_conn| {
            raw_conn.injected_clientbound_packets.push(raw);
        });
    }
    /// Every message of type `M` written from now on, collected by an
    /// `Update` system that runs last.
    pub fn record_messages<M: Message + Clone>(&mut self) -> Arc<Mutex<Vec<M>>> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        self.app
            .add_systems(bevy_app::PostUpdate, move |mut reader: MessageReader<M>| {
                l.lock().extend(reader.read().cloned());
            });
        log
    }
    /// The reason of every `DisconnectEvent` from now on (`None` for one
    /// without a reason).
    pub fn record_disconnects(&mut self) -> Arc<Mutex<Vec<Option<String>>>> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        self.app.add_systems(
            bevy_app::Last,
            move |mut reader: MessageReader<DisconnectEvent>| {
                l.lock().extend(
                    reader
                        .read()
                        .map(|d| d.reason.as_ref().map(|r| r.to_string())),
                );
            },
        );
        log
    }
    pub fn write_message(&mut self, message: impl Message) {
        self.app.world_mut().write_message(message);
    }
    pub fn trigger<'a>(&mut self, event: impl Event<Trigger<'a>: Default>) {
        self.app.world_mut().trigger(event);
    }

    pub fn tick(&mut self) {
        tick_app(&mut self.app);
    }
    pub fn update(&mut self) {
        self.app.update();
    }

    pub fn minecraft_entity_id(&self) -> MinecraftEntityId {
        self.component::<MinecraftEntityId>()
    }

    pub fn component<T: Component + Clone>(&self) -> T {
        self.app.world().get::<T>(self.entity).unwrap().clone()
    }
    pub fn get_component<T: Component + Clone>(&self) -> Option<T> {
        self.app.world().get::<T>(self.entity).cloned()
    }
    pub fn has_component<T: Component>(&self) -> bool {
        self.app.world().get::<T>(self.entity).is_some()
    }
    pub fn with_component<T: Component>(&self, f: impl FnOnce(&T)) {
        f(self.app.world().entity(self.entity).get::<T>().unwrap());
    }
    pub fn query_self<D: QueryData, R>(&mut self, f: impl FnOnce(QueryItem<D>) -> R) -> R {
        let ecs = self.app.world_mut();
        let mut qs = ecs.query::<D>();
        let res = qs.get_mut(ecs, self.entity).unwrap_or_else(|_| {
            panic!(
                "Our client is missing a required component {:?}",
                any::type_name::<D>()
            )
        });
        f(res)
    }

    pub fn with_component_mut<T: Component<Mutability = Mutable>>(
        &mut self,
        f: impl FnOnce(&mut T),
    ) {
        f(&mut self
            .app
            .world_mut()
            .entity_mut(self.entity)
            .get_mut::<T>()
            .unwrap());
    }
    pub fn resource<T: Resource + Clone>(&self) -> T {
        self.app.world().get_resource::<T>().unwrap().clone()
    }
    pub fn with_resource<T: Resource>(&self, f: impl FnOnce(&T)) {
        f(self.app.world().get_resource::<T>().unwrap());
    }
    pub fn with_resource_mut<T: Resource<Mutability = Mutable>>(&mut self, f: impl FnOnce(Mut<T>)) {
        f(self.app.world_mut().get_resource_mut::<T>().unwrap());
    }

    pub fn chunk(&self, chunk_pos: ChunkPos) -> Option<Arc<RwLock<Chunk>>> {
        self.component::<WorldHolder>()
            .shared
            .read()
            .chunks
            .get(&chunk_pos)
    }
    pub fn get_block_state(&self, pos: BlockPos) -> Option<BlockState> {
        self.component::<WorldHolder>()
            .shared
            .read()
            .get_block_state(pos)
    }

    /// Put a real loopback socket under the client, in the game state
    /// (no compression, no encryption), and return the server's end.
    pub fn connect_socket(&mut self) -> tokio::net::TcpStream {
        let (server, raw_conn, socket) = self.rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let (server, _) = listener.accept().await.unwrap();
            let conn = azalea_protocol::connect::Connection::new_from_stream(client)
                .await
                .unwrap()
                .login()
                .config()
                .game();
            let (read, write) = conn.into_split_raw();
            let socket = read.socket.clone().unwrap();
            (
                server,
                RawConnection::new(read, write, ConnectionProtocol::Game),
                socket,
            )
        });
        self.app
            .world_mut()
            .entity_mut(self.entity)
            .insert((raw_conn, crate::connection::ConnectionSocket(socket)));
        server
    }

    /// A fresh client in the login state on a real loopback socket (no
    /// compression, no encryption yet), as `join` leaves it right after the
    /// connection is made, with `account`; returns the server's end. Nothing
    /// is sent yet (not even the login `Hello`).
    pub fn new_login_over_socket(
        account: crate::account::Account,
    ) -> (Self, tokio::net::TcpStream) {
        let mut app = create_simulation_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (server, raw_conn, socket) = rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let (server, _) = listener.accept().await.unwrap();
            let conn = azalea_protocol::connect::Connection::new_from_stream(client)
                .await
                .unwrap()
                .login();
            let (read, write) = conn.into_split_raw();
            let socket = read.socket.clone().unwrap();
            (
                server,
                RawConnection::new(read, write, ConnectionProtocol::Login),
                socket,
            )
        });
        let mut entity = app.world_mut().spawn_empty();
        let id = entity.id();
        let mut player = create_local_player_bundle(id, ConnectionProtocol::Login);
        player.raw_connection = raw_conn;
        entity.insert((
            player,
            account,
            crate::packet::login::InLoginState,
            crate::connection::ConnectionSocket(socket),
            ClientInformation::default(),
        ));
        crate::attach_hooks::reconcile_one(app.world_mut(), id);
        tick_app(&mut app);
        (
            Self {
                app,
                entity: id,
                rt,
            },
            server,
        )
    }

    pub fn disconnect(&mut self) {
        // send DisconnectEvent
        self.app.world_mut().write_message(DisconnectEvent {
            entity: self.entity,
            reason: None,
        });
    }
}

#[derive(Clone)]
pub struct SentPackets {
    pub list: Arc<Mutex<VecDeque<ServerboundGamePacket>>>,
}
impl SentPackets {
    pub fn new(simulation: &mut Simulation) -> Self {
        let sent_packets = SentPackets {
            list: Default::default(),
        };

        let simulation_entity = simulation.entity;
        let sent_packets_clone = sent_packets.clone();
        simulation
            .app
            .add_observer(move |send_game_packet: On<SendGamePacketEvent>| {
                if send_game_packet.sent_by == simulation_entity {
                    sent_packets_clone
                        .list
                        .lock()
                        .push_back(send_game_packet.packet.clone())
                }
            });

        sent_packets
    }

    pub fn clear(&self) {
        self.list.lock().clear();
    }

    pub fn expect_tick_end(&self) {
        self.expect("TickEnd", |p| {
            matches!(p, ServerboundGamePacket::ClientTickEnd(_))
        });
    }
    pub fn expect_pong(&self, id: u32) {
        self.expect(
            &format!("Ping {{ id: {id} }}"),
            |p| matches!(p, ServerboundGamePacket::Pong(pong) if pong.id == id),
        );
    }
    pub fn expect_empty(&self) {
        let sent_packet = self.next();
        if sent_packet.is_some() {
            panic!("Expected no packet, got {sent_packet:?}");
        }
    }
    pub fn expect(
        &self,
        expected_formatted: &str,
        check: impl FnOnce(&ServerboundGamePacket) -> bool,
    ) {
        let sent_packet = self.next();
        if let Some(sent_packet) = sent_packet {
            if !check(&sent_packet) {
                panic!("Expected {expected_formatted}, got {sent_packet:?}");
            }
        } else {
            panic!("Expected {expected_formatted}, got nothing");
        }
    }

    pub fn maybe_expect(&self, check: impl FnOnce(&ServerboundGamePacket) -> bool) {
        let sent_packet = self.peek();
        if let Some(sent_packet) = sent_packet
            && check(&sent_packet)
        {
            self.next();
        }
    }

    pub fn next(&self) -> Option<ServerboundGamePacket> {
        self.list.lock().pop_front()
    }
    pub fn peek(&self) -> Option<ServerboundGamePacket> {
        self.list.lock().front().cloned()
    }
}

fn create_local_player_bundle(
    entity: Entity,
    connection_protocol: ConnectionProtocol,
) -> LocalPlayerBundle {
    let raw_connection = RawConnection::new_networkless(connection_protocol);

    let world = World::default();
    let world_holder = WorldHolder::new(entity, Arc::new(RwLock::new(world)));

    LocalPlayerBundle {
        raw_connection,
        world_holder,
        metadata: PlayerMetadataBundle::default(),
    }
}

fn create_simulation_app() -> App {
    let mut app = App::new();

    let mut plugins = bevy_app::PluginGroup::build(crate::DefaultPlugins);
    #[cfg(feature = "log")]
    {
        plugins = plugins.disable::<bevy_log::LogPlugin>();
    }

    app.add_plugins(plugins);

    app.edit_schedule(bevy_app::Main, |schedule| {
        // makes test results more reproducible
        schedule.set_executor(SingleThreadedExecutor::new());
    });
    app
}

fn tick_app(app: &mut App) {
    app.update();
    app.world_mut().run_schedule(GameTick);
}

/// A packet's bytes (id and body) cut after `keep` body bytes, so the body
/// can't be decoded.
pub fn truncated_packet<P: ProtocolPacket + Debug>(
    packet: impl Packet<P>,
    keep: usize,
) -> Box<[u8]> {
    let raw = azalea_protocol::write::serialize_packet(&packet.into_variant()).unwrap();
    let id_len = raw.iter().position(|b| b & 0x80 == 0).unwrap() + 1;
    let end = (id_len + keep).min(raw.len() - 1);
    raw[..end].into()
}

pub fn default_login_packet() -> ClientboundLogin {
    make_basic_login_packet(
        DimensionKind::new_raw(0), // overworld
        Identifier::new("minecraft:overworld"),
    )
}

pub fn make_basic_login_packet(
    dimension_type: DimensionKind,
    dimension: Identifier,
) -> ClientboundLogin {
    ClientboundLogin {
        player_id: MinecraftEntityId(0),
        hardcore: false,
        levels: vec![],
        max_players: 20,
        chunk_radius: 8,
        simulation_distance: 8,
        reduced_debug_info: false,
        show_death_screen: true,
        do_limited_crafting: false,
        common: CommonPlayerSpawnInfo {
            dimension_type,
            dimension,
            seed: 0,
            game_type: GameMode::Survival,
            previous_game_type: OptionalGameType(None),
            is_debug: false,
            is_flat: false,
            last_death_location: None,
            portal_cooldown: 0,
            sea_level: 63,
        },
        enforces_secure_chat: false,
    }
}

pub fn make_basic_respawn_packet(
    dimension_type: DimensionKind,
    dimension: Identifier,
) -> ClientboundRespawn {
    ClientboundRespawn {
        common: CommonPlayerSpawnInfo {
            dimension_type,
            dimension,
            seed: 0,
            game_type: GameMode::Survival,
            previous_game_type: OptionalGameType(None),
            is_debug: false,
            is_flat: false,
            last_death_location: None,
            portal_cooldown: 0,
            sea_level: 63,
        },
        data_to_keep: 0,
    }
}

pub fn make_basic_empty_chunk(
    pos: ChunkPos,
    section_count: usize,
) -> ClientboundLevelChunkWithLight {
    let mut chunk_bytes = Vec::new();
    let mut sections = Vec::new();
    for _ in 0..section_count {
        sections.push(Section::new(
            0,
            PalettedContainer::<BlockState>::new(),
            PalettedContainer::<Biome>::new(),
        ));
    }
    // the sections aren't prefixed with their count
    for section in &sections {
        section.azalea_write(&mut chunk_bytes).unwrap();
    }

    ClientboundLevelChunkWithLight {
        x: pos.x,
        z: pos.z,
        chunk_data: ClientboundLevelChunkPacketData {
            heightmaps: Default::default(),
            data: Arc::new(chunk_bytes.into()),
            block_entities: vec![],
        },
        light_data: ClientboundLightUpdatePacketData::default(),
    }
}

pub fn make_basic_add_entity(
    entity_type: EntityKind,
    id: i32,
    position: impl Into<Vec3>,
) -> ClientboundAddEntity {
    ClientboundAddEntity {
        id: id.into(),
        uuid: Uuid::from_u128(1234),
        entity_type,
        position: position.into(),
        x_rot: 0,
        y_rot: 0,
        y_head_rot: 0,
        data: 0,
        movement: QuantizedVelocity::default(),
    }
}

#![allow(clippy::redundant_field_names, reason = "Triggered by `Error` derive")]

use std::{
    fmt::Debug,
    io::Cursor,
    mem,
    sync::{
        Arc,
        atomic::{self, AtomicBool},
    },
};

use azalea_protocol::{
    connect::{RawReadConnection, RawWriteConnection},
    packets::{
        ConnectionProtocol, Packet, ProtocolPacket, config::ClientboundConfigPacket,
        game::ClientboundGamePacket, login::ClientboundLoginPacket,
    },
    read::{ReadPacketError, deserialize_packet},
    write::serialize_packet,
};
use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use bevy_tasks::futures_lite::future;
use thiserror::Error;
use tracing::{debug, error, info, trace};

mod reader;
mod writer;

pub use reader::{CIPHER_WAIT_CAP, INBOUND_BUDGET, RawFrame, RawFrameHook};
pub use writer::{
    ConnectionWriter, EnqueueTap, OutboundStage, Outgoing, Packets, Stamp, WRITE_QUEUE_CAP,
    WriteSource, in_enqueue_tap,
};

use super::packet::{
    config::ReceiveConfigPacketEvent, game::ReceiveGamePacketEvent, login::ReceiveLoginPacketEvent,
};
use crate::{
    attach_hooks::InboundFrameTap,
    bad_packet,
    packet::{config, game, login},
};

pub struct ConnectionPlugin;
impl Plugin for ConnectionPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(PreUpdate, (read_packets, poll_all_writer_tasks).chain());
    }
}

/// The threshold a `LoginCompression` packet sets. A negative one turns
/// compression off, as in vanilla's `Connection.setupCompression`. Reading it
/// as `threshold as u32` would give about 4 G instead: compression on, and
/// every packet framed with a data-length prefix the server does not expect.
pub(crate) fn compression_threshold(t: i32) -> Option<u32> {
    if t < 0 { None } else { Some(t as u32) }
}

/// The most frames that one [`read_packets`] run takes from one connection.
///
/// A run stops after this many frames, or once it has taken at least
/// [`READ_RUN_BYTES`] bytes (checked before each frame, so the last frame can
/// go over). The rest waits for the next run; the reader stops reading the
/// socket at [`reader::INBOUND_BUDGET`]. The frame tap's limits,
/// [`FRAME_TAP_CAP`](crate::attach_hooks::FRAME_TAP_CAP) and
/// [`FRAME_TAP_BYTES_CAP`](crate::attach_hooks::FRAME_TAP_BYTES_CAP), are four
/// times these, so one run can't fill the tap.
pub const READ_RUN_FRAMES: usize = crate::attach_hooks::FRAME_TAP_CAP / 4;
/// Once one [`read_packets`] run has taken at least this many frame bytes
/// from a connection, it takes no more frames. This is not a hard limit: the
/// last frame can go over it. See [`READ_RUN_FRAMES`].
pub const READ_RUN_BYTES: usize = crate::attach_hooks::FRAME_TAP_BYTES_CAP / 4;
// network-safe: compile-time const assert, never evaluated at run time
const _: () = assert!(READ_RUN_FRAMES * 4 <= crate::attach_hooks::FRAME_TAP_CAP);
// network-safe: compile-time const assert, never evaluated at run time
const _: () = assert!(READ_RUN_BYTES * 4 <= crate::attach_hooks::FRAME_TAP_BYTES_CAP);

/// What one [`read_packets`] run took from one connection.
#[derive(Default)]
struct ReadRun {
    frames: usize,
    bytes: usize,
}

impl ReadRun {
    /// Whether the run may take another frame.
    fn more(&self) -> bool {
        self.frames < READ_RUN_FRAMES && self.bytes < READ_RUN_BYTES
    }
    fn took(&mut self, len: usize) {
        self.frames += 1;
        self.bytes += len;
    }
}

#[allow(clippy::type_complexity)]
pub fn read_packets(
    ecs: &mut World,
    entity_and_conn_query: &mut QueryState<(Entity, &mut RawConnection)>,
    conn_query: &mut QueryState<&mut RawConnection>,
    mut entities_handling_packets: Local<Vec<Entity>>,
    mut entities_with_injected_packets: Local<Vec<(Entity, Vec<Box<[u8]>>)>>,
) {
    entities_handling_packets.clear();
    entities_with_injected_packets.clear();
    for (entity, mut raw_conn) in entity_and_conn_query.iter_mut(ecs) {
        if !raw_conn.injected_clientbound_packets.is_empty() {
            entities_with_injected_packets.push((
                entity,
                mem::take(&mut raw_conn.injected_clientbound_packets),
            ));
        }

        if raw_conn.network.is_none() {
            // no network connection, don't bother with the normal packet
            // handling
            continue;
        }

        entities_handling_packets.push(entity);
    }

    let mut queued_packet_events = QueuedPacketEvents::default();

    // handle injected packets, see the comment on
    // RawConnection::injected_clientbound_packets for more info
    for (entity, raw_packets) in entities_with_injected_packets.drain(..) {
        for raw_packet in raw_packets {
            let Ok(conn) = conn_query.get(ecs, entity) else {
                break;
            };
            if !conn.is_alive {
                // closed by the bad packet policy
                break;
            }
            let state = conn.state;

            trace!("Received injected packet with bytes: {raw_packet:?}");
            read_one_packet(ecs, raw_packet, entity, state, &mut queued_packet_events);
        }
    }

    for &entity in entities_handling_packets.iter() {
        let has_tap = ecs.get::<InboundFrameTap>(entity).is_some();
        let mut run = ReadRun::default();
        while run.more() {
            let Ok(mut conn) = conn_query.get_mut(ecs, entity) else {
                break;
            };
            let Some(net_conn) = conn.net_conn() else {
                // closed (by the bad packet policy, or a handler)
                break;
            };
            // frames the reader task split, in order, each with the state it
            // was split in
            let read_res = match net_conn.reader.try_next() {
                reader::Next::Frame(state, raw) => Ok(Some((state, raw))),
                reader::Next::Empty => Ok(None),
                reader::Next::Error(e) => Err(e),
                // our own code stopped the reader (the frame hook panicked)
                reader::Next::Fault(reason) => {
                    close_for_fault(ecs, entity, reason);
                    break;
                }
                // the ECS never answered the encryption request: report it as
                // an auth failure, with the reason
                reader::Next::CipherTimeout(reason) => {
                    ecs.write_message(crate::login::AuthFailedEvent {
                        entity,
                        error: reason.clone(),
                        invalid_session: false,
                        rate_limited: false,
                    });
                    close_for_fault(ecs, entity, reason);
                    break;
                }
                // the reader task panicked (reported with its owner) or was
                // dropped: the connection can't be read any more
                reader::Next::Gone => {
                    close_for_fault(
                        ecs,
                        entity,
                        "the connection's reader task stopped".to_owned(),
                    );
                    break;
                }
            };
            match read_res {
                Ok(Some((state, raw_packet))) => {
                    run.took(raw_packet.len());
                    if has_tap && let Some(mut tap) = ecs.get_mut::<InboundFrameTap>(entity) {
                        // a tapped frame is shared with the tap's reader
                        let raw_packet: Arc<[u8]> = Arc::from(raw_packet);
                        tap.push(state, raw_packet.clone());
                        read_one_packet(ecs, raw_packet, entity, state, &mut queued_packet_events);
                    } else {
                        read_one_packet(ecs, raw_packet, entity, state, &mut queued_packet_events);
                    }
                }
                Ok(None) => {
                    // no packets available
                    break;
                }
                Err(err) => {
                    log_for_error(&err);

                    match &*err {
                        ReadPacketError::IoError { .. } | ReadPacketError::ConnectionClosed => {
                            info!("Server closed connection");
                            // ungraceful disconnect :(
                            conn.network = None;
                            // setting this will make us send a DisconnectEvent
                            conn.is_alive = false;
                        }
                        // bad length, inflate failure, size mismatch: the
                        // byte stream is lost (counted by the reader)
                        _ => bad_packet::handle_frame_error(ecs, entity, &err),
                    }

                    break;
                }
            }
        }
    }

    queued_packet_events.write_messages(ecs);
}

/// The protocol state of a serverbound packet enum (the state its ids mean),
/// for the writer's [`Stamp`].
fn serverbound_state<P: 'static>() -> ConnectionProtocol {
    use std::any::TypeId;

    use azalea_protocol::packets::{
        config::ServerboundConfigPacket, game::ServerboundGamePacket,
        handshake::ServerboundHandshakePacket, login::ServerboundLoginPacket,
        status::ServerboundStatusPacket,
    };
    let t = TypeId::of::<P>();
    if t == TypeId::of::<ServerboundGamePacket>() {
        ConnectionProtocol::Game
    } else if t == TypeId::of::<ServerboundConfigPacket>() {
        ConnectionProtocol::Configuration
    } else if t == TypeId::of::<ServerboundLoginPacket>() {
        ConnectionProtocol::Login
    } else if t == TypeId::of::<ServerboundStatusPacket>() {
        ConnectionProtocol::Status
    } else if t == TypeId::of::<ServerboundHandshakePacket>() {
        ConnectionProtocol::Handshake
    } else {
        // not a serverbound enum (a test writing as a server): stamped as
        // game, which no writer user looks at for it
        debug!(
            "a write of {} stamped as the game state",
            std::any::type_name::<P>()
        );
        ConnectionProtocol::Game
    }
}

/// Close the connection because of our own code, not the server (a hook in a
/// connection task panicked, or the reader task died): the socket is shut
/// down and a `DisconnectEvent` with `reason` follows. The panic itself was
/// reported to the task panic reporter.
fn close_for_fault(ecs: &mut World, entity: Entity, reason: String) {
    error!("closing the connection: {reason}");
    if let Some(socket) = ecs.get::<ConnectionSocket>(entity) {
        let _ = socket.0.shutdown(std::net::Shutdown::Both);
    }
    if let Some(mut conn) = ecs.get_mut::<RawConnection>(entity) {
        conn.close(reason);
    }
}

/// Decode and handle one raw packet; a packet that can't be decoded goes to
/// the bad packet policy.
///
/// There is no hook to change the bytes here. Tests corrupt packets either in
/// the networkless simulation (`Simulation::receive_raw_packet`) or on the
/// wire, in a proxy between the client and the server. That way nothing in a
/// real connection's path can be told to alter packets.
/// Decode one frame and run its handlers.
///
/// The frame is decoded where it is. It becomes an `Arc`, which for a boxed
/// frame is a copy of its bytes, only if it can't be decoded and the bad
/// packet policy has to keep it.
fn read_one_packet(
    ecs: &mut World,
    raw_packet: impl AsRef<[u8]> + Into<Arc<[u8]>>,
    entity: Entity,
    state: ConnectionProtocol,
    queued_packet_events: &mut QueuedPacketEvents,
) {
    let read = handle_raw_packet(
        ecs,
        raw_packet.as_ref(),
        entity,
        state,
        queued_packet_events,
    );
    if let Err(e) = read {
        bad_packet::handle_bad_packet(ecs, entity, state, raw_packet.into(), &e);
    }
}

fn poll_all_writer_tasks(mut conn_query: Query<(&mut RawConnection, Option<&ConnectionSocket>)>) {
    for (mut conn, socket) in conn_query.iter_mut() {
        if let Some(net_conn) = &mut conn.network {
            // this needs to be done at some point every update to make sure
            // packets are actually sent to the network

            if net_conn.poll_writer().is_some() {
                // means the writer task ended, and dropping its write half
                // sent a FIN. Shut down both halves, as `close_for_fault`
                // does. Otherwise the read half stays open while the program
                // holds a duplicate of the socket.
                if let Some(s) = socket {
                    let _ = s.0.shutdown(std::net::Shutdown::Both);
                }
                let reason = net_conn.writer.abort_reason();
                conn.network = None;
                conn.is_alive = false;
                if conn.close_reason.is_none() {
                    conn.close_reason = reason;
                }
            }
        }
    }
}

#[derive(Default)]
pub struct QueuedPacketEvents {
    login: Vec<ReceiveLoginPacketEvent>,
    config: Vec<ReceiveConfigPacketEvent>,
    game: Vec<ReceiveGamePacketEvent>,
}
impl QueuedPacketEvents {
    fn write_messages(&mut self, ecs: &mut World) {
        ecs.write_message_batch(self.login.drain(..));
        ecs.write_message_batch(self.config.drain(..));
        ecs.write_message_batch(self.game.drain(..));
    }
}

fn log_for_error(error: &ReadPacketError) {
    if !matches!(*error, ReadPacketError::ConnectionClosed) {
        error!("Error reading packet from Client: {error:?}");
    }
}

/// An owned duplicate of the socket of the client's current connection,
/// taken when the connection was made (before its stream was split).
///
/// For closing the connection from outside the ECS, for example from a
/// watchdog thread while the bot's own thread is stuck:
/// `socket.shutdown(Shutdown::Both)` ends it for both halves and the server
/// sees a normal disconnect. Replaced on every new connection.
#[derive(Clone, Component, Debug)]
pub struct ConnectionSocket(pub std::sync::Arc<socket2::Socket>);

/// The client's connection to the server.
#[derive(Component)]
pub struct RawConnection {
    /// The network connection to the server.
    ///
    /// This isn't guaranteed to be present, for example during the main packet
    /// handlers or at all times during tests.
    ///
    /// You shouldn't rely on this. Instead, use the events for sending packets
    /// like [`SendGamePacketEvent`](crate::packet::game::SendGamePacketEvent) /
    /// [`SendConfigPacketEvent`](crate::packet::config::SendConfigPacketEvent)
    /// / [`SendLoginPacketEvent`](crate::packet::login::SendLoginPacketEvent).
    ///
    /// To check if we haven't disconnected from the server, use
    /// [`Self::is_alive`].
    pub(crate) network: Option<NetworkConnection>,
    pub state: ConnectionProtocol,
    pub(crate) is_alive: bool,
    /// Why we closed the connection ourselves, if we did (sent as the
    /// reason of the `DisconnectEvent`).
    pub(crate) close_reason: Option<String>,

    /// This exists for internal testing purposes and probably shouldn't be used
    /// for normal bots.
    ///
    /// It's basically a way to make our client think it received a packet from
    /// the server without needing to interact with the network.
    pub injected_clientbound_packets: Vec<Box<[u8]>>,
}
impl RawConnection {
    pub fn new(
        reader: RawReadConnection,
        writer: RawWriteConnection,
        state: ConnectionProtocol,
    ) -> Self {
        Self::with_configs(
            reader,
            writer,
            state,
            reader::ReaderConfig::default(),
            writer::WriterConfig::default(),
        )
    }

    pub(crate) fn with_configs(
        read: RawReadConnection,
        write: RawWriteConnection,
        state: ConnectionProtocol,
        reader_config: reader::ReaderConfig,
        writer_config: writer::WriterConfig,
    ) -> Self {
        let (writer, write_task) = writer::writer(write.write_stream, writer_config);
        // a connection handed over mid-login keeps its encoding state, in
        // channel order before anything else
        if let Some(cipher) = write.enc_cipher {
            let _ = writer.set_encryption(cipher);
        }
        if write.compression_threshold.is_some() {
            let _ = writer.set_compression_threshold(write.compression_threshold);
        }
        let (reader, read_task) = reader::reader(read, state, writer.clone(), reader_config);

        // Compat: the tasks use tokio IO and timers
        let writer_task = crate::task_pool::owner::spawn_io(async_compat::Compat::new(write_task));
        let reader_task = crate::task_pool::owner::spawn_io(async_compat::Compat::new(read_task));

        let mut conn = Self::new_networkless(state);
        conn.network = Some(NetworkConnection {
            reader,
            reader_task,
            writer,
            writer_task,
        });

        conn
    }

    pub fn new_networkless(state: ConnectionProtocol) -> Self {
        Self {
            network: None,
            state,
            is_alive: true,
            close_reason: None,
            injected_clientbound_packets: Vec::new(),
        }
    }

    pub fn is_alive(&self) -> bool {
        self.is_alive
    }

    /// Why we closed the connection ourselves, if we did.
    pub fn close_reason(&self) -> Option<&str> {
        self.close_reason.as_deref()
    }

    /// Close the connection from our side: the network halves are dropped
    /// and a `DisconnectEvent` with `reason` follows. Use
    /// [`bad_packet::close_connection`] to also shut down the socket at once.
    pub fn close(&mut self, reason: String) {
        self.network = None;
        self.is_alive = false;
        if self.close_reason.is_none() {
            self.close_reason = Some(reason);
        }
    }

    /// Write a packet to the server without emitting any events.
    ///
    /// This is called by the handlers for [`SendGamePacketEvent`],
    /// [`SendConfigPacketEvent`], and [`SendLoginPacketEvent`].
    ///
    /// [`SendGamePacketEvent`]: crate::packet::game::SendGamePacketEvent
    /// [`SendConfigPacketEvent`]: crate::packet::config::SendConfigPacketEvent
    /// [`SendLoginPacketEvent`]: crate::packet::login::SendLoginPacketEvent
    pub fn write<P: ProtocolPacket + Debug + 'static>(
        &mut self,
        packet: impl Packet<P>,
    ) -> Result<(), WritePacketError> {
        if let Some(network) = &mut self.network {
            network.write(packet)?;
        } else {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, atomic::Ordering::Relaxed) {
                debug!(
                    "tried to write packet to the network but there is no NetworkConnection. if you're trying to send a packet from the handler function, use self.write instead"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn write_game_packet(
        &mut self,
        packet: &azalea_protocol::packets::game::ServerboundGamePacket,
        forwarded: bool,
    ) -> Result<(), WritePacketError> {
        let Some(network) = &mut self.network else {
            if !forwarded {
                static WARNED: AtomicBool = AtomicBool::new(false);
                if !WARNED.swap(true, atomic::Ordering::Relaxed) {
                    debug!(
                        "tried to write packet to the network but there is no NetworkConnection. if you're trying to send a packet from the handler function, use self.write instead"
                    );
                }
            }
            return Ok(());
        };
        let raw_packet = serialize_packet(packet)?;
        let stamp = if forwarded {
            Stamp::forwarded(ConnectionProtocol::Game)
        } else {
            Stamp::ecs(ConnectionProtocol::Game)
        };
        network.write_raw_stamped(stamp, raw_packet)
    }

    /// Write a packet that is already encoded (id and body, as an attached
    /// client sent it) through this connection's compression and cipher.
    /// The writer task does this and stamps it [`WriteSource::Forwarded`].
    /// The packet is written only if the connection is in `state`.
    ///
    /// No event is sent for it, so the game send observer (and its gate)
    /// never sees it.
    pub fn write_forwarded(
        &mut self,
        state: ConnectionProtocol,
        raw_packet: &[u8],
    ) -> Result<(), WritePacketError> {
        if self.state != state {
            return Err(WritePacketError::WrongState {
                expected: state,
                got: self.state,
            });
        }
        let Some(network) = &mut self.network else {
            return Err(WritePacketError::NotConnected);
        };
        network.write_raw_stamped(Stamp::forwarded(state), raw_packet.into())
    }

    pub fn net_conn(&mut self) -> Option<&mut NetworkConnection> {
        self.network.as_mut()
    }

    /// A handle to this connection's writer channel, for writers outside
    /// the ECS. `None` without a network connection.
    pub fn writer(&self) -> Option<ConnectionWriter> {
        self.network.as_ref().map(|n| n.writer.clone())
    }

    /// Set (or remove) the hook the reader task runs on every frame before
    /// the ECS sees it. Per connection: set it again after a reconnect.
    /// Returns whether there is a network connection to set it on.
    pub fn set_frame_hook(&mut self, hook: Option<std::sync::Arc<dyn RawFrameHook>>) -> bool {
        let Some(network) = &self.network else {
            return false;
        };
        network.reader.shared.set_hook(hook);
        true
    }

    /// Wake `wake` after each inbound frame. Set once per connection.
    pub fn set_frame_wake(&self, wake: crate::FrameWake) {
        if let Some(network) = &self.network {
            let _ = network.reader.shared.wake.set(wake);
        }
    }
}

pub fn handle_raw_packet(
    ecs: &mut World,
    raw_packet: &[u8],
    entity: Entity,
    state: ConnectionProtocol,
    queued_packet_events: &mut QueuedPacketEvents,
) -> Result<(), Box<ReadPacketError>> {
    let stream = &mut Cursor::new(raw_packet);
    match state {
        ConnectionProtocol::Handshake => {
            // network-safe: we never set a connection to the handshake state
            // (it's only the first packet we send)
            unreachable!()
        }
        ConnectionProtocol::Game => {
            let packet = Arc::new(deserialize_packet::<ClientboundGamePacket>(stream)?);
            trace!("Packet: {packet:?}");
            game::process_packet(ecs, entity, packet.as_ref());
            queued_packet_events
                .game
                .push(ReceiveGamePacketEvent { entity, packet });
        }
        ConnectionProtocol::Status => {
            // network-safe: we never set a connection to the status state (a
            // client app only logs in)
            unreachable!()
        }
        ConnectionProtocol::Login => {
            let packet = Arc::new(deserialize_packet::<ClientboundLoginPacket>(stream)?);
            trace!("Packet: {packet:?}");
            login::process_packet(ecs, entity, &packet);
            queued_packet_events
                .login
                .push(ReceiveLoginPacketEvent { entity, packet });
        }
        ConnectionProtocol::Configuration => {
            let packet = Arc::new(deserialize_packet::<ClientboundConfigPacket>(stream)?);
            trace!("Packet: {packet:?}");
            config::process_packet(ecs, entity, &packet);
            queued_packet_events
                .config
                .push(ReceiveConfigPacketEvent { entity, packet });
        }
    };

    Ok(())
}

pub struct NetworkConnection {
    /// The ECS side of the reader task (frames in, the cipher out).
    reader: reader::ReaderHandle,
    /// Owns the read half; dropping it stops reading.
    #[allow(dead_code)]
    reader_task: bevy_tasks::Task<()>,
    /// The ordered channel to the writer task, which compresses and
    /// encrypts.
    writer: ConnectionWriter,
    pub writer_task: bevy_tasks::Task<()>,
}
impl NetworkConnection {
    pub fn write<P: ProtocolPacket + Debug + 'static>(
        &mut self,
        packet: impl Packet<P>,
    ) -> Result<(), WritePacketError> {
        let packet = packet.into_variant();
        let raw_packet = serialize_packet(&packet)?;
        self.write_raw_stamped(Stamp::ecs(serverbound_state::<P>()), raw_packet)
    }

    /// Queue a plain encoded packet (id and body) made for `state`; the
    /// writer task compresses and encrypts it.
    pub fn write_raw(
        &mut self,
        state: ConnectionProtocol,
        raw_packet: &[u8],
    ) -> Result<(), WritePacketError> {
        self.writer.send(Stamp::ecs(state), raw_packet.into())
    }

    fn write_raw_stamped(
        &mut self,
        stamp: Stamp,
        raw_packet: Box<[u8]>,
    ) -> Result<(), WritePacketError> {
        self.writer.send(stamp, raw_packet)
    }

    /// The writer channel's handle.
    pub fn writer(&self) -> &ConnectionWriter {
        &self.writer
    }

    /// Makes sure packets get sent and returns Some(()) if the connection has
    /// closed.
    pub fn poll_writer(&mut self) -> Option<()> {
        let poll_once_res = future::poll_once(&mut self.writer_task);
        future::block_on(poll_once_res)
    }

    /// Set the compression threshold of packets written from now on (an
    /// ordered control message in the writer channel). The reader task
    /// applies `LoginCompression` to the read side by itself.
    pub fn set_compression_threshold(&mut self, threshold: Option<u32>) {
        trace!("Set compression threshold to {threshold:?}");
        let _ = self.writer.set_compression_threshold(threshold);
    }
    /// Set the encryption key that is used to encrypt and decrypt packets.
    ///
    /// The same key is used for both reading and writing: packets queued
    /// from now on are encrypted (an ordered control message in the writer
    /// channel, so a packet queued before, like `Key`, goes out plain), and
    /// the reader task, paused after the encryption request, gets the
    /// cipher.
    pub fn set_encryption_key(&mut self, key: [u8; 16]) {
        trace!("Enabled protocol encryption");
        let (enc_cipher, dec_cipher) = azalea_crypto::create_cipher(&key);
        let _ = self.writer.set_encryption(enc_cipher);
        self.reader.set_cipher(dec_cipher);
    }
}

#[derive(Debug, Error)]
pub enum WritePacketError {
    #[error("Wrong protocol state: expected {expected:?}, got {got:?}")]
    WrongState {
        expected: ConnectionProtocol,
        got: ConnectionProtocol,
    },
    #[error("no network connection")]
    NotConnected,
    #[error(transparent)]
    Encoding(#[from] azalea_protocol::write::PacketEncodeError),
    /// The connection's writer is gone (the connection was dropped or
    /// closed, or its writer task stopped).
    #[error("the connection's writer is closed")]
    Closed,
    /// The writer channel holds more than [`WRITE_QUEUE_CAP`] bytes; the
    /// writer was stopped and the connection closes.
    #[error("the connection's write queue is over its cap")]
    QueueFull,
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use azalea_protocol::connect::Connection;
    use bevy_ecs::system::RunSystemOnce;
    use bevy_tasks::{AsyncComputeTaskPool, ComputeTaskPool, IoTaskPool, TaskPoolBuilder};

    use super::*;

    /// A run stops after [`READ_RUN_FRAMES`] frames, or once it has taken at
    /// least [`READ_RUN_BYTES`] bytes. It always takes at least one frame, and
    /// the last frame can go over the byte size.
    #[test]
    fn a_read_run_is_bounded_in_frames_and_bytes() {
        let mut run = ReadRun::default();
        let mut n = 0;
        while run.more() {
            run.took(3);
            n += 1;
        }
        assert_eq!(n, READ_RUN_FRAMES, "tiny frames: the frame bound");
        let mut run = ReadRun::default();
        let mut n = 0;
        while run.more() {
            run.took(64 << 10);
            n += 1;
        }
        assert_eq!(
            n,
            READ_RUN_BYTES / (64 << 10),
            "64 KiB frames: the byte bound"
        );
        let mut run = ReadRun::default();
        assert!(run.more(), "a run always takes one frame");
        run.took(READ_RUN_BYTES * 3);
        assert!(!run.more());
    }

    /// A frame that counts how often it is made into an `Arc`.
    struct CountedFrame<'a>(Box<[u8]>, &'a std::cell::Cell<usize>);

    impl AsRef<[u8]> for CountedFrame<'_> {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }

    impl From<CountedFrame<'_>> for Arc<[u8]> {
        fn from(frame: CountedFrame<'_>) -> Self {
            frame.1.set(frame.1.get() + 1);
            Arc::from(frame.0)
        }
    }

    /// A frame is decoded from the bytes the reader handed over. Only one
    /// that can't be decoded is made into an `Arc`, for the bad packet
    /// policy.
    #[test]
    fn a_frame_is_copied_only_when_it_cannot_be_decoded() {
        use azalea_protocol::{
            packets::game::{ClientboundGamePacket, ClientboundSetHealth},
            write::serialize_packet,
        };

        use crate::test_utils::prelude::*;

        let _lock = crate::test_utils::tracing::init_expecting_errors();
        let mut simulation = Simulation::new(ConnectionProtocol::Game);
        simulation.receive_packet(default_login_packet());
        simulation.tick();
        let entity = simulation.entity;
        let frame = serialize_packet(&ClientboundGamePacket::SetHealth(ClientboundSetHealth {
            health: 7.,
            food: 20,
            saturation: 5.,
        }))
        .unwrap();
        let made_into_an_arc = std::cell::Cell::new(0);
        let mut queued = QueuedPacketEvents::default();
        let ecs = simulation.app.world_mut();

        let whole = CountedFrame(frame.clone(), &made_into_an_arc);
        read_one_packet(ecs, whole, entity, ConnectionProtocol::Game, &mut queued);
        assert_eq!(made_into_an_arc.get(), 0);
        assert_eq!(queued.game.len(), 1, "decoded and handled");

        let cut_short = CountedFrame(frame[..frame.len() - 1].into(), &made_into_an_arc);
        read_one_packet(
            ecs,
            cut_short,
            entity,
            ConnectionProtocol::Game,
            &mut queued,
        );
        assert_eq!(made_into_an_arc.get(), 1);
        assert_eq!(queued.game.len(), 1);
    }

    #[test]
    fn a_full_write_queue_closes_the_connection_with_its_reason() {
        let _lock = crate::test_utils::tracing::init_expecting_errors();
        IoTaskPool::get_or_init(|| TaskPoolBuilder::new().num_threads(1).build());
        ComputeTaskPool::get_or_init(|| TaskPoolBuilder::new().num_threads(1).build());
        AsyncComputeTaskPool::get_or_init(|| TaskPoolBuilder::new().num_threads(1).build());
        let rt = writer::tests::rt();
        let (client, _server) = rt.block_on(writer::tests::pair());
        // the server never reads
        let conn = rt.block_on(async {
            let (read, write) = Connection::new_from_stream(client)
                .await
                .unwrap()
                .login()
                .into_split_raw();
            RawConnection::with_configs(
                read,
                write,
                ConnectionProtocol::Game,
                reader::ReaderConfig::default(),
                writer::WriterConfig {
                    queue_cap: 1 << 20,
                    write_cap: Duration::from_secs(60),
                },
            )
        });
        let mut world = World::new();
        let e = world.spawn(conn).id();
        let mut full = false;
        for _ in 0..4000 {
            match world
                .get_mut::<RawConnection>(e)
                .unwrap()
                .net_conn()
                .unwrap()
                .write_raw(ConnectionProtocol::Game, &vec![0u8; 64 << 10])
            {
                Ok(()) => {}
                Err(WritePacketError::QueueFull) => {
                    full = true;
                    break;
                }
                Err(e) => panic!("{e}"),
            }
            bevy_tasks::tick_global_task_pools_on_main_thread();
        }
        assert!(full);
        let t0 = Instant::now();
        while world.get::<RawConnection>(e).unwrap().network.is_some()
            && t0.elapsed() < Duration::from_secs(5)
        {
            world.run_system_once(poll_all_writer_tasks).unwrap();
            // this crate's tests have single-threaded pools: run the IO
            // tasks here
            bevy_tasks::tick_global_task_pools_on_main_thread();
            std::thread::sleep(Duration::from_millis(5));
        }
        let conn = world.get::<RawConnection>(e).unwrap();
        assert!(conn.network.is_none(), "the writer task didn't end");
        assert!(!conn.is_alive());
        assert!(
            conn.close_reason()
                .is_some_and(|r| r.contains("write queue over cap")),
            "{:?}",
            conn.close_reason()
        );
    }
}

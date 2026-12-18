//! The reader task.
//!
//! One task per connection owns reading, decryption, frame splitting and
//! decompression. For each frame it tracks the connection state the frame
//! changes, runs the raw frame hook, then forwards the frame to the ECS, where
//! `read_packets` decodes and handles it. State that changes between two reads
//! is tracked here, so a frame is never split or decrypted with stale state:
//! - `LoginCompression` applies to the read side before the next frame is split
//!   (`LoginFinished` usually comes in the same TCP read);
//! - after forwarding `Hello` (the encryption request) the reader stops reading
//!   the socket until the ECS sends it the cipher; bytes already buffered after
//!   the `Hello` frame are decrypted then (the server sends nothing between
//!   `Hello` and its encrypted stream);
//! - the protocol state follows `LoginFinished`, `FinishConfiguration` and
//!   `StartConfiguration`.

use std::{
    future::Future,
    io::Cursor,
    panic::AssertUnwindSafe,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use azalea_auth::game_profile::GameProfile;
use azalea_buf::AzBufVar;
use azalea_crypto::Aes128CfbDec;
use azalea_protocol::{
    connect::RawReadConnection,
    packets::{
        ConnectionProtocol, ProtocolPacket,
        config::{ClientboundConfigPacket, ClientboundFinishConfiguration},
        game::{ClientboundGamePacket, ClientboundStartConfiguration},
        login::{
            ClientboundHello, ClientboundLoginCompression, ClientboundLoginFinished,
            ClientboundLoginPacket,
        },
    },
    read::{ReadPacketError, read_raw_packet_from_buffer},
};
use bevy_tasks::futures_lite::future;
use parking_lot::RwLock;
use tokio::{
    io::AsyncReadExt,
    net::tcp::OwnedReadHalf,
    sync::{Semaphore, mpsc},
};
use tracing::{error, trace, warn};

use super::writer::ConnectionWriter;
use crate::task_pool::owner;

/// The most frame bytes the reader forwards that the ECS hasn't taken yet.
/// Past it the reader stops reading the socket until `read_packets` drains
/// (the back-pressure the kernel buffer gave when the ECS read the socket
/// itself). Only an ECS that stopped running `read_packets` keeps the reader
/// there, and that is an ECS stall, which a stall watchdog should catch.
pub const INBOUND_BUDGET: usize = 16 << 20;

/// The longest the reader waits for the cipher after forwarding `Hello`.
/// While it waits the reader keeps reading the socket (without decrypting),
/// so the server's kick and EOF are seen at once. The auth task is capped at
/// `AUTH_CAP` and closes the connection with an `AuthFailedEvent` when it
/// fails, so this cap only trips if the ECS never answers the `Hello` while
/// the server keeps the socket open (a server that allows a long login): the
/// connection then closes with the stated reason and an `AuthFailedEvent`.
pub const CIPHER_WAIT_CAP: Duration =
    Duration::from_secs(crate::task_pool::owner::AUTH_CAP.as_secs() + 10);

/// The most bytes the paused reader buffers before the cipher comes (the
/// server sends nothing between `Hello` and the encrypted stream but its
/// first encrypted packets, or a kick). Past it the connection closes.
pub const PAUSED_BUFFER_CAP: usize = 1 << 20;

/// Socket reads go into a buffer of this size.
const READ_CHUNK: usize = 16 * 1024;

/// One frame as the reader task forwards it, given to a [`RawFrameHook`].
#[derive(Clone, Copy, Debug)]
pub struct RawFrame<'a> {
    /// The state the frame was split in (the state it is decoded in).
    pub state: ConnectionProtocol,
    /// Packet id and body, decrypted and decompressed.
    pub raw: &'a [u8],
    /// 0 for the connection's first frame, then +1 per frame.
    pub index: u64,
}

/// Runs in the reader task for every frame, after the reader's state tracking
/// and before the frame goes to the ECS
/// ([`RawConnection::set_frame_hook`](super::RawConnection::set_frame_hook)).
///
/// Observe-only: it gets the frame's bytes, never a way to change or drop the
/// frame. It runs on a shared IO thread, so it must be quick and must
/// not block. It may write through the connection's writer.
///
/// The reader runs ahead of the ECS, so the hook can see frames the ECS never
/// handles (those after a bad packet that makes the ECS close the
/// connection). A panic in the hook is caught, reported to the task panic
/// reporter, and closes the connection with reason "the raw frame hook
/// panicked".
pub trait RawFrameHook: Send + Sync {
    fn on_frame(&self, frame: &RawFrame<'_>, writer: &ConnectionWriter);
}

pub(crate) enum ReaderMsg {
    Frame {
        state: ConnectionProtocol,
        raw: Box<[u8]>,
        permits: u32,
    },
    /// The reader stopped: EOF, an IO error, a frame error or the cipher cap.
    /// Nothing follows.
    Error(Box<ReadPacketError>),
    /// The reader stopped because of our own code (the frame hook panicked)
    /// or a cap: the connection closes with this reason. Nothing follows.
    Fault(String),
    /// No cipher within [`CIPHER_WAIT_CAP`] after `Hello`: the connection
    /// closes with this reason and an `AuthFailedEvent`. Nothing follows.
    CipherTimeout(String),
}

pub(crate) enum ReaderControl {
    Cipher(Box<Aes128CfbDec>),
}

#[derive(Default)]
pub(crate) struct ReaderShared {
    pub hook: RwLock<Option<Arc<dyn RawFrameHook>>>,
    pub hook_present: AtomicBool,
    /// Woken after each frame outside of play, so login and configuration
    /// don't wait for the next tick.
    pub wake: std::sync::OnceLock<crate::FrameWake>,
}

impl ReaderShared {
    pub(crate) fn set_hook(&self, hook: Option<Arc<dyn RawFrameHook>>) {
        let present = hook.is_some();
        *self.hook.write() = hook;
        self.hook_present.store(present, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ReaderConfig {
    pub budget: usize,
    pub cipher_wait_cap: Duration,
}

impl Default for ReaderConfig {
    fn default() -> Self {
        Self {
            budget: INBOUND_BUDGET,
            cipher_wait_cap: CIPHER_WAIT_CAP,
        }
    }
}

/// The ECS side of a reader task.
pub(crate) struct ReaderHandle {
    frames: mpsc::UnboundedReceiver<ReaderMsg>,
    budget: Arc<Semaphore>,
    control: mpsc::UnboundedSender<ReaderControl>,
    pub shared: Arc<ReaderShared>,
}

pub(crate) enum Next {
    Frame(ConnectionProtocol, Box<[u8]>),
    Error(Box<ReadPacketError>),
    Fault(String),
    CipherTimeout(String),
    /// Nothing forwarded yet.
    Empty,
    /// The reader is gone without an error (it panicked, or was dropped).
    Gone,
}

impl ReaderHandle {
    /// The next forwarded frame, without waiting.
    pub fn try_next(&mut self) -> Next {
        match self.frames.try_recv() {
            Ok(ReaderMsg::Frame {
                state,
                raw,
                permits,
            }) => {
                self.budget.add_permits(permits as usize);
                Next::Frame(state, raw)
            }
            Ok(ReaderMsg::Error(e)) => Next::Error(e),
            Ok(ReaderMsg::Fault(r)) => Next::Fault(r),
            Ok(ReaderMsg::CipherTimeout(r)) => Next::CipherTimeout(r),
            Err(mpsc::error::TryRecvError::Empty) => Next::Empty,
            Err(mpsc::error::TryRecvError::Disconnected) => Next::Gone,
        }
    }

    /// Give the reader the cipher (it is paused after `Hello`, waiting).
    pub fn set_cipher(&self, cipher: Aes128CfbDec) {
        let _ = self.control.send(ReaderControl::Cipher(Box::new(cipher)));
    }
}

struct Ids {
    hello: u32,
    login_finished: u32,
    login_compression: u32,
    finish_configuration: u32,
    start_configuration: u32,
}

/// Chat packet ids in play (protocol 769). A chat line wakes the runner, so
/// bots that answer commands don't wait up to a tick to see them.
const CHAT_IDS: [u32; 3] = [
    30,  // disguised_chat
    59,  // player_chat
    115, // system_chat
];

static IDS: LazyLock<Ids> = LazyLock::new(|| Ids {
    hello: ClientboundLoginPacket::Hello(ClientboundHello {
        server_id: String::new(),
        public_key: Vec::new(),
        challenge: Vec::new(),
        should_authenticate: false,
    })
    .id(),
    login_finished: ClientboundLoginPacket::LoginFinished(ClientboundLoginFinished {
        game_profile: GameProfile::new(Default::default(), String::new()),
    })
    .id(),
    login_compression: ClientboundLoginPacket::LoginCompression(ClientboundLoginCompression {
        compression_threshold: 0,
    })
    .id(),
    finish_configuration: ClientboundConfigPacket::FinishConfiguration(
        ClientboundFinishConfiguration,
    )
    .id(),
    start_configuration: ClientboundGamePacket::StartConfiguration(ClientboundStartConfiguration)
        .id(),
});

/// Only the packet id is read (and the threshold of `LoginCompression`). If
/// the ECS fails to decode one of these packets, the bad packet policy closes
/// the connection (login packets and both configuration switches are
/// critical), so a disagreement never outlives the connection. Returns
/// whether the reader must pause for the cipher after forwarding the frame,
/// and the packet id if one could be read.
fn track(
    raw: &[u8],
    state: &mut ConnectionProtocol,
    threshold: &mut Option<u32>,
) -> (bool, Option<u32>) {
    let mut c = Cursor::new(raw);
    let Ok(id) = u32::azalea_read_var(&mut c) else {
        return (false, None);
    };
    let ids = &*IDS;
    match *state {
        ConnectionProtocol::Login => {
            if id == ids.login_compression {
                if let Ok(t) = i32::azalea_read_var(&mut c) {
                    // as the ECS's handler: a negative threshold turns
                    // compression off (vanilla's `setupCompression`)
                    trace!("reader: compression threshold {t}");
                    *threshold = super::compression_threshold(t);
                }
            } else if id == ids.login_finished {
                *state = ConnectionProtocol::Configuration;
            } else if id == ids.hello {
                return (true, Some(id));
            }
        }
        ConnectionProtocol::Configuration => {
            if id == ids.finish_configuration {
                *state = ConnectionProtocol::Game;
            }
        }
        ConnectionProtocol::Game if id == ids.start_configuration => {
            *state = ConnectionProtocol::Configuration;
        }
        _ => {}
    }
    (false, Some(id))
}

/// A reader handle and the task future that owns `conn`'s read half. Spawn
/// the future (on the IO pool, inside `async_compat`). Dropping the spawned
/// task stops reading.
pub(crate) fn reader(
    conn: RawReadConnection,
    state: ConnectionProtocol,
    writer: ConnectionWriter,
    config: ReaderConfig,
) -> (ReaderHandle, impl Future<Output = ()> + Send + 'static) {
    let (tx, rx) = mpsc::unbounded_channel();
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let budget = Arc::new(Semaphore::new(config.budget));
    let shared = Arc::new(ReaderShared::default());
    let handle = ReaderHandle {
        frames: rx,
        budget: budget.clone(),
        control: control_tx,
        shared: shared.clone(),
    };
    let task = read_task(conn, state, tx, control_rx, budget, shared, writer, config);
    (handle, task)
}

#[allow(clippy::too_many_arguments)]
async fn read_task(
    mut conn: RawReadConnection,
    mut state: ConnectionProtocol,
    tx: mpsc::UnboundedSender<ReaderMsg>,
    mut control: mpsc::UnboundedReceiver<ReaderControl>,
    budget: Arc<Semaphore>,
    shared: Arc<ReaderShared>,
    writer: ConnectionWriter,
    config: ReaderConfig,
) {
    let mut index: u64 = 0;
    let mut chunk = vec![0u8; READ_CHUNK];
    // the socket ended while the reader was paused for the cipher: reported
    // once the plaintext before it is forwarded
    let mut ended: Option<ReadPacketError> = None;
    let stop = |e: ReadPacketError| {
        let _ = tx.send(ReaderMsg::Error(Box::new(e)));
    };
    loop {
        // split every whole frame in the buffer
        loop {
            let raw = match read_raw_packet_from_buffer::<OwnedReadHalf>(
                &mut conn.buffer,
                conn.compression_threshold,
            ) {
                Ok(Some(raw)) => raw,
                Ok(None) => break,
                Err(e) => {
                    let _ = tx.send(ReaderMsg::Error(e));
                    return;
                }
            };
            // the state the frame was split in (the state it is decoded in)
            let frame_state = state;
            let (pause, packet_id) = track(&raw, &mut state, &mut conn.compression_threshold);
            if shared.hook_present.load(Ordering::SeqCst)
                && let Some(hook) = &*shared.hook.read()
            {
                let frame = RawFrame {
                    state: frame_state,
                    raw: &raw,
                    index,
                };
                if let Err(payload) =
                    std::panic::catch_unwind(AssertUnwindSafe(|| hook.on_frame(&frame, &writer)))
                {
                    // our own code, not the server: reported as a panic, and
                    // the connection closes with that reason
                    owner::report_caught_panic(&*payload);
                    let reason = format!(
                        "the raw frame hook panicked: {}",
                        owner::panic_message(&*payload)
                    );
                    error!("{reason}");
                    let _ = tx.send(ReaderMsg::Fault(reason));
                    return;
                }
            }
            index += 1;

            let wake = frame_state != ConnectionProtocol::Game
                || packet_id.is_some_and(|id| CHAT_IDS.contains(&id));
            let permits = raw.len().clamp(1, config.budget) as u32;
            match budget.acquire_many(permits).await {
                Ok(p) => p.forget(),
                // never closed
                Err(_) => return,
            }
            if tx
                .send(ReaderMsg::Frame {
                    state: frame_state,
                    raw,
                    permits,
                })
                .is_err()
            {
                // the ECS side is gone
                return;
            }
            // in play, frames wait for the next tick, as in vanilla, except
            // chat; login and configuration go on at once
            if wake && let Some(w) = shared.wake.get() {
                w.wake();
            }

            if pause {
                trace!("reader: paused for the cipher");
                match wait_for_cipher(&mut conn, &mut control, &mut chunk, config).await {
                    Paused::Cipher(cipher) => install_cipher(&mut conn, cipher),
                    Paused::CipherThenEnded(cipher, e) => {
                        install_cipher(&mut conn, cipher);
                        ended = Some(e);
                    }
                    // the connection was dropped
                    Paused::Dropped => return,
                    // the server closed (a slow login's kick): what it sent
                    // since the Hello is plaintext, it never got a key; split
                    // and forward it, then report the close
                    Paused::Ended(e) => ended = Some(e),
                    Paused::TimedOut => {
                        let reason = format!(
                            "no cipher {:?} after the encryption request",
                            config.cipher_wait_cap
                        );
                        warn!("{reason}");
                        let _ = tx.send(ReaderMsg::CipherTimeout(reason));
                        return;
                    }
                    Paused::Overflow => {
                        let reason = format!(
                            "the server sent over {PAUSED_BUFFER_CAP} bytes before the cipher"
                        );
                        error!("{reason}");
                        let _ = tx.send(ReaderMsg::Fault(reason));
                        return;
                    }
                }
            }
        }

        if let Some(e) = ended.take() {
            stop(e);
            return;
        }

        // a cipher that came without a pause (not in the protocol)
        while let Ok(ReaderControl::Cipher(c)) = control.try_recv() {
            install_cipher(&mut conn, *c);
        }

        let n = match conn.read_stream.read(&mut chunk).await {
            Ok(0) => {
                stop(ReadPacketError::ConnectionClosed);
                return;
            }
            Ok(n) => n,
            Err(e) => {
                stop(ReadPacketError::IoError { source: e });
                return;
            }
        };
        // network-safe: n is at most the chunk's length
        let bytes = &mut chunk[..n];
        if let Some(cipher) = &mut conn.dec_cipher {
            azalea_crypto::decrypt_packet(cipher, bytes);
        }
        conn.buffer.get_mut().extend_from_slice(bytes);
    }
}

enum Paused {
    Cipher(Aes128CfbDec),
    /// The cipher was waiting when the socket ended.
    CipherThenEnded(Aes128CfbDec, ReadPacketError),
    Dropped,
    Ended(ReadPacketError),
    TimedOut,
    Overflow,
}

/// Wait for the cipher, reading the socket meanwhile: bytes go into the
/// buffer as they are (not decrypted, not split). If the cipher comes,
/// [`install_cipher`] decrypts them; if the socket ends first, they are
/// plaintext (the server never got our key).
async fn wait_for_cipher(
    conn: &mut RawReadConnection,
    control: &mut mpsc::UnboundedReceiver<ReaderControl>,
    chunk: &mut [u8],
    config: ReaderConfig,
) -> Paused {
    let deadline = tokio::time::Instant::now() + config.cipher_wait_cap;
    loop {
        enum Ev {
            Control(Option<ReaderControl>),
            Read(std::io::Result<usize>),
            TimedOut,
        }
        let ev = future::or(
            async { Ev::Control(control.recv().await) },
            future::or(
                async { Ev::Read(conn.read_stream.read(chunk).await) },
                async {
                    tokio::time::sleep_until(deadline).await;
                    Ev::TimedOut
                },
            ),
        )
        .await;
        match ev {
            Ev::Control(Some(ReaderControl::Cipher(c))) => return Paused::Cipher(*c),
            Ev::Control(None) => return Paused::Dropped,
            Ev::Read(Ok(0)) => {
                return ended_or_cipher(control, ReadPacketError::ConnectionClosed);
            }
            Ev::Read(Ok(n)) => {
                // network-safe: n is at most the chunk's length
                conn.buffer.get_mut().extend_from_slice(&chunk[..n]);
                if conn.buffer.get_ref().len() > PAUSED_BUFFER_CAP {
                    return Paused::Overflow;
                }
            }
            Ev::Read(Err(e)) => {
                return ended_or_cipher(control, ReadPacketError::IoError { source: e });
            }
            Ev::TimedOut => return Paused::TimedOut,
        }
    }
}

/// The socket ended while paused. If the cipher is already waiting (the
/// server answered our key and closed before the reader saw the cipher), the
/// buffer is ciphertext: install it; else the buffer is plaintext.
fn ended_or_cipher(
    control: &mut mpsc::UnboundedReceiver<ReaderControl>,
    e: ReadPacketError,
) -> Paused {
    match control.try_recv() {
        Ok(ReaderControl::Cipher(c)) => Paused::CipherThenEnded(*c, e),
        Err(_) => Paused::Ended(e),
    }
}

fn install_cipher(conn: &mut RawReadConnection, mut cipher: Aes128CfbDec) {
    // bytes buffered after the Hello frame were read before the cipher, but
    // the server sent them after it got our key
    let start = (conn.buffer.position() as usize).min(conn.buffer.get_ref().len());
    // network-safe: start is at most the length (min above)
    let rest = &mut conn.buffer.get_mut()[start..];
    if !rest.is_empty() {
        azalea_crypto::decrypt_packet(&mut cipher, rest);
    }
    conn.dec_cipher = Some(cipher);
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc, Mutex as StdMutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use azalea_protocol::{
        connect::Connection,
        packets::{config, game},
        write::{encode_to_network_packet, serialize_packet},
    };
    use tokio::{io::AsyncWriteExt, net::TcpStream, runtime::Runtime};

    use super::*;
    use crate::connection::writer::{
        self, Stamp, WriterConfig,
        tests::{pair, rt},
    };

    #[test]
    fn chat_ids_match_the_protocol() {
        let chat = ClientboundGamePacket::SystemChat(game::ClientboundSystemChat {
            content: Default::default(),
            overlay: false,
        });
        assert_eq!(chat.id(), CHAT_IDS[2]);
        let raw = serialize_packet(&chat).unwrap();
        let mut state = ConnectionProtocol::Game;
        let mut threshold = None;
        assert!(CHAT_IDS.contains(&track(&raw, &mut state, &mut threshold).1.unwrap()));
        let raw = serialize_packet(&ClientboundGamePacket::StartConfiguration(
            ClientboundStartConfiguration,
        ))
        .unwrap();
        assert!(!CHAT_IDS.contains(&track(&raw, &mut state, &mut threshold).1.unwrap()));
    }

    const KEY: [u8; 16] = [3; 16];

    fn login_compression(t: i32) -> Box<[u8]> {
        serialize_packet(&ClientboundLoginPacket::LoginCompression(
            ClientboundLoginCompression {
                compression_threshold: t,
            },
        ))
        .unwrap()
    }
    fn login_finished() -> Box<[u8]> {
        serialize_packet(&ClientboundLoginPacket::LoginFinished(
            ClientboundLoginFinished {
                game_profile: GameProfile::new(Default::default(), "bot".into()),
            },
        ))
        .unwrap()
    }
    fn hello() -> Box<[u8]> {
        serialize_packet(&ClientboundLoginPacket::Hello(ClientboundHello {
            server_id: String::new(),
            public_key: vec![1, 2, 3],
            challenge: vec![4, 5],
            should_authenticate: false,
        }))
        .unwrap()
    }
    fn config_keep_alive(id: u64) -> Box<[u8]> {
        serialize_packet(&ClientboundConfigPacket::KeepAlive(
            config::ClientboundKeepAlive { id },
        ))
        .unwrap()
    }
    fn config_big(len: usize) -> Box<[u8]> {
        serialize_packet(&ClientboundConfigPacket::CustomPayload(
            config::ClientboundCustomPayload {
                identifier: "azalea:test".into(),
                data: vec![0x42; len].into(),
            },
        ))
        .unwrap()
    }
    fn finish_configuration() -> Box<[u8]> {
        serialize_packet(&ClientboundConfigPacket::FinishConfiguration(
            ClientboundFinishConfiguration,
        ))
        .unwrap()
    }
    fn game_keep_alive(id: u64) -> Box<[u8]> {
        serialize_packet(&ClientboundGamePacket::KeepAlive(
            game::ClientboundKeepAlive { id },
        ))
        .unwrap()
    }
    fn start_configuration() -> Box<[u8]> {
        serialize_packet(&ClientboundGamePacket::StartConfiguration(
            ClientboundStartConfiguration,
        ))
        .unwrap()
    }

    fn wire(raws: &[&[u8]], threshold: Option<u32>) -> Vec<u8> {
        let mut out = Vec::new();
        for r in raws {
            out.extend(encode_to_network_packet(r, threshold, &mut None));
        }
        out
    }

    struct Harness {
        rt: Runtime,
        server: TcpStream,
        handle: ReaderHandle,
        writer: writer::ConnectionWriter,
    }

    fn harness(state: ConnectionProtocol, config: ReaderConfig) -> Harness {
        let rt = rt();
        let (client, server) = rt.block_on(pair());
        let (read, write) = rt.block_on(async {
            Connection::new_from_stream(client)
                .await
                .unwrap()
                .login()
                .into_split_raw()
        });
        let (writer, wtask) = writer::writer(write.write_stream, WriterConfig::default());
        rt.spawn(wtask);
        let (handle, task) = reader(read, state, writer.clone(), config);
        rt.spawn(task);
        Harness {
            rt,
            server,
            handle,
            writer,
        }
    }

    impl Harness {
        fn send(&mut self, bytes: &[u8]) {
            self.rt.block_on(async {
                self.server.write_all(bytes).await.unwrap();
                self.server.flush().await.unwrap();
            });
        }
        /// Wait for `n` frames (or an error) for at most `within`.
        fn frames(&mut self, n: usize, within: Duration) -> Vec<(ConnectionProtocol, Box<[u8]>)> {
            let end = Instant::now() + within;
            let mut out = Vec::new();
            while out.len() < n && Instant::now() < end {
                match self.handle.try_next() {
                    Next::Frame(s, r) => out.push((s, r)),
                    Next::Empty => std::thread::sleep(Duration::from_millis(2)),
                    Next::Error(e) => panic!("reader error: {e}"),
                    Next::Fault(r) | Next::CipherTimeout(r) => panic!("reader fault: {r}"),
                    Next::Gone => panic!("reader gone"),
                }
            }
            out
        }
        fn error(&mut self, within: Duration) -> Box<ReadPacketError> {
            let end = Instant::now() + within;
            while Instant::now() < end {
                match self.handle.try_next() {
                    Next::Error(e) => return e,
                    Next::Fault(r) | Next::CipherTimeout(r) => panic!("reader fault: {r}"),
                    Next::Frame(..) | Next::Empty => std::thread::sleep(Duration::from_millis(2)),
                    Next::Gone => panic!("reader gone without an error"),
                }
            }
            panic!("no reader error within {within:?}");
        }
    }

    use ConnectionProtocol::{Configuration as C, Game as G, Login as L};

    #[test]
    fn compression_and_login_finished_in_one_read() {
        let mut r = harness(L, ReaderConfig::default());
        let big = config_big(600);
        let mut bytes = wire(&[&login_compression(256)], None);
        bytes.extend(wire(
            &[&login_finished(), &config_keep_alive(5), &big],
            Some(256),
        ));
        r.send(&bytes);
        let got = r.frames(4, Duration::from_secs(2));
        assert_eq!(
            got,
            vec![
                (L, login_compression(256)),
                (L, login_finished()),
                (C, config_keep_alive(5)),
                (C, big),
            ]
        );
    }

    #[test]
    fn ciphertext_after_hello_waits_for_the_cipher() {
        let mut r = harness(L, ReaderConfig::default());
        // the encrypted stream comes in the same write as the Hello: the
        // reader must not split or decrypt it before the cipher arrives
        let (mut enc, dec) = azalea_crypto::create_cipher(&KEY);
        let mut bytes = wire(&[&hello()], None);
        let mut secret = wire(&[&login_compression(256)], None);
        secret.extend(wire(&[&login_finished()], Some(256)));
        azalea_crypto::encrypt_packet(&mut enc, &mut secret);
        bytes.extend(&secret);
        r.send(&bytes);
        assert_eq!(r.frames(1, Duration::from_secs(2)), vec![(L, hello())]);
        // the auth delay: nothing more while paused
        std::thread::sleep(Duration::from_millis(200));
        assert!(matches!(r.handle.try_next(), Next::Empty));
        r.handle.set_cipher(dec);
        assert_eq!(
            r.frames(2, Duration::from_secs(2)),
            vec![(L, login_compression(256)), (L, login_finished())]
        );
        // later reads are decrypted too
        let mut more = wire(&[&config_keep_alive(9), &config_big(700)], Some(256));
        azalea_crypto::encrypt_packet(&mut enc, &mut more);
        r.send(&more);
        assert_eq!(
            r.frames(2, Duration::from_secs(2)),
            vec![(C, config_keep_alive(9)), (C, config_big(700))]
        );
    }

    #[test]
    fn no_cipher_within_the_cap_ends_the_reader() {
        let _lock = crate::test_utils::tracing::init_expecting_errors();
        let mut r = harness(
            L,
            ReaderConfig {
                cipher_wait_cap: Duration::from_millis(150),
                ..ReaderConfig::default()
            },
        );
        r.send(&wire(&[&hello()], None));
        assert_eq!(r.frames(1, Duration::from_secs(2)), vec![(L, hello())]);
        let end = Instant::now() + Duration::from_secs(2);
        let reason = loop {
            match r.handle.try_next() {
                Next::CipherTimeout(reason) => break reason,
                Next::Empty if Instant::now() < end => std::thread::sleep(Duration::from_millis(2)),
                _ => panic!("expected the cipher timeout"),
            }
        };
        assert!(reason.contains("no cipher"), "{reason}");
    }

    #[test]
    fn reconfiguration_during_play_in_one_read() {
        let mut r = harness(G, ReaderConfig::default());
        r.send(&wire(
            &[
                &game_keep_alive(1),
                &start_configuration(),
                &config_keep_alive(2),
                &finish_configuration(),
                &game_keep_alive(3),
            ],
            None,
        ));
        assert_eq!(
            r.frames(5, Duration::from_secs(2)),
            vec![
                (G, game_keep_alive(1)),
                (G, start_configuration()),
                (C, config_keep_alive(2)),
                (C, finish_configuration()),
                (G, game_keep_alive(3)),
            ]
        );
    }

    #[test]
    fn eof_comes_after_the_frames_before_it() {
        let mut r = harness(G, ReaderConfig::default());
        r.send(&wire(&[&game_keep_alive(1)], None));
        r.rt.block_on(r.server.shutdown()).unwrap();
        assert_eq!(
            r.frames(1, Duration::from_secs(2)),
            vec![(G, game_keep_alive(1))]
        );
        assert!(matches!(
            *r.error(Duration::from_secs(2)),
            ReadPacketError::ConnectionClosed
        ));
    }

    struct Count(
        AtomicUsize,
        StdMutex<Vec<(ConnectionProtocol, u64, Box<[u8]>)>>,
    );
    impl RawFrameHook for Count {
        fn on_frame(&self, frame: &RawFrame<'_>, writer: &ConnectionWriter) {
            self.0.fetch_add(1, Ordering::SeqCst);
            self.1
                .lock()
                .unwrap()
                .push((frame.state, frame.index, frame.raw.into()));
            // answer a keep-alive from the reader, before the ECS
            if frame.raw == &*game_keep_alive(77) {
                writer
                    .send(Stamp::ecs(ConnectionProtocol::Game), vec![0x7e, 1].into())
                    .unwrap();
            }
        }
    }

    #[test]
    fn the_inbound_budget_stops_reading_until_drained() {
        let mut r = harness(
            G,
            ReaderConfig {
                budget: 1000,
                ..ReaderConfig::default()
            },
        );
        let hook = Arc::new(Count(AtomicUsize::new(0), StdMutex::new(Vec::new())));
        r.handle.shared.set_hook(Some(hook.clone()));
        let raws: Vec<Box<[u8]>> = (0..10)
            .map(|i| {
                let mut v = game_keep_alive(i).to_vec();
                v.resize(400, 0);
                v.into_boxed_slice()
            })
            .collect();
        let refs: Vec<&[u8]> = raws.iter().map(|r| &**r).collect();
        r.send(&wire(&refs, None));
        // 2 frames fit in the budget, the third waits for it (its hook ran)
        let t0 = Instant::now();
        while hook.0.load(Ordering::SeqCst) < 3 && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(hook.0.load(Ordering::SeqCst), 3);
        let got = r.frames(10, Duration::from_secs(2));
        assert_eq!(got.len(), 10);
        assert_eq!(hook.0.load(Ordering::SeqCst), 10);
        let seen = hook.1.lock().unwrap();
        assert!(
            seen.iter()
                .enumerate()
                .all(|(i, (s, idx, raw))| *s == G && *idx == i as u64 && *raw == raws[i])
        );
    }

    #[test]
    fn the_hook_writes_before_the_ecs_reads() {
        let mut r = harness(G, ReaderConfig::default());
        let hook = Arc::new(Count(AtomicUsize::new(0), StdMutex::new(Vec::new())));
        r.handle.shared.set_hook(Some(hook.clone()));
        r.send(&wire(&[&game_keep_alive(77)], None));
        // nobody drains the reader: the reply comes from the hook alone
        let reply = r.rt.block_on(async {
            let mut b = [0u8; 3];
            tokio::time::timeout(
                Duration::from_secs(2),
                tokio::io::AsyncReadExt::read_exact(&mut r.server, &mut b),
            )
            .await
            .unwrap()
            .unwrap();
            b
        });
        assert_eq!(reply, [2, 0x7e, 1]);
        drop(r.writer);
    }

    #[test]
    fn packet_ids_are_the_state_switches() {
        let mut state = L;
        let mut threshold = None;
        assert!(track(&hello(), &mut state, &mut threshold).0);
        assert!(!track(&login_compression(64), &mut state, &mut threshold).0);
        assert_eq!(threshold, Some(64));
        // a negative threshold turns compression off (vanilla), not ~4 G
        assert!(!track(&login_compression(-1), &mut state, &mut threshold).0);
        assert_eq!(threshold, None);
        assert!(!track(&login_compression(64), &mut state, &mut threshold).0);
        assert!(!track(&login_finished(), &mut state, &mut threshold).0);
        assert_eq!(state, C);
        // the same ids in another state switch nothing
        assert!(!track(&config_keep_alive(1), &mut state, &mut threshold).0);
        assert_eq!(state, C);
        assert!(!track(&finish_configuration(), &mut state, &mut threshold).0);
        assert_eq!(state, G);
        assert!(!track(&finish_configuration(), &mut state, &mut threshold).0);
        assert_eq!(state, G, "{:?}", finish_configuration());
        assert!(!track(&start_configuration(), &mut state, &mut threshold).0);
        assert_eq!(state, C);
        assert_eq!(threshold, Some(64));
    }

    fn login_disconnect() -> Box<[u8]> {
        serialize_packet(&ClientboundLoginPacket::LoginDisconnect(
            azalea_protocol::packets::login::ClientboundLoginDisconnect {
                reason: "slow login".into(),
            },
        ))
        .unwrap()
    }

    #[test]
    fn a_kick_while_paused_for_the_cipher_is_seen_at_once() {
        let mut r = harness(L, ReaderConfig::default());
        r.send(&wire(&[&hello()], None));
        assert_eq!(r.frames(1, Duration::from_secs(2)), vec![(L, hello())]);
        // a slow sessionserver: the server times the login out before the
        // cipher comes, with a plaintext disconnect (it never got a key)
        std::thread::sleep(Duration::from_millis(50));
        r.send(&wire(&[&login_disconnect()], None));
        r.rt.block_on(r.server.shutdown()).unwrap();
        let t0 = Instant::now();
        assert_eq!(
            r.frames(1, Duration::from_secs(2)),
            vec![(L, login_disconnect())]
        );
        assert!(matches!(
            *r.error(Duration::from_secs(2)),
            ReadPacketError::ConnectionClosed
        ));
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    struct Panics;
    impl RawFrameHook for Panics {
        fn on_frame(&self, _frame: &RawFrame<'_>, _writer: &ConnectionWriter) {
            panic!("injected hook panic");
        }
    }

    #[test]
    fn a_panicking_hook_stops_the_reader_with_its_reason() {
        let _lock = crate::test_utils::tracing::init_expecting_errors();
        let mut r = harness(G, ReaderConfig::default());
        r.handle.shared.set_hook(Some(Arc::new(Panics)));
        r.send(&wire(&[&game_keep_alive(1)], None));
        let end = Instant::now() + Duration::from_secs(2);
        let reason = loop {
            match r.handle.try_next() {
                Next::Fault(reason) => break reason,
                Next::Empty if Instant::now() < end => std::thread::sleep(Duration::from_millis(2)),
                other => panic!(
                    "expected a fault, got {}",
                    match other {
                        Next::Frame(..) => "a frame",
                        Next::Error(_) => "an error",
                        Next::Gone => "gone",
                        _ => "nothing",
                    }
                ),
            }
        };
        assert!(
            reason.contains("frame hook panicked: injected hook panic"),
            "{reason}"
        );
    }

    #[test]
    fn the_paused_buffer_is_capped() {
        let _lock = crate::test_utils::tracing::init_expecting_errors();
        let mut r = harness(L, ReaderConfig::default());
        r.send(&wire(&[&hello()], None));
        assert_eq!(r.frames(1, Duration::from_secs(2)), vec![(L, hello())]);
        r.send(&vec![0u8; PAUSED_BUFFER_CAP + 4096]);
        let end = Instant::now() + Duration::from_secs(5);
        let reason = loop {
            match r.handle.try_next() {
                Next::Fault(reason) => break reason,
                Next::Empty if Instant::now() < end => std::thread::sleep(Duration::from_millis(2)),
                _ => panic!("expected the paused buffer cap"),
            }
        };
        assert!(reason.contains("before the cipher"), "{reason}");
    }
}

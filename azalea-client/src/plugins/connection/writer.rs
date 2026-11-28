//! The writer task, which owns encoding.
//!
//! Every writer (Azalea's send observers, the attach proxy's
//! `write_forwarded`, and the immediate path through a [`ConnectionWriter`])
//! puts plain encoded packets (packet id and body) into one ordered channel.
//! The writer task compresses and encrypts each message when it takes it off
//! the channel, with the threshold and cipher set by earlier control messages
//! in the same channel, so a packet is always encoded with the wire's state at
//! its place in the stream. A batch is encoded into one buffer and written
//! with one write, so nothing interleaves inside it.

use std::{
    fmt,
    future::Future,
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use azalea_crypto::Aes128CfbEnc;
use azalea_protocol::packets::ConnectionProtocol;
use bevy_tasks::futures_lite::future;
use parking_lot::{Mutex, RwLock};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::{Notify, mpsc},
};
use tracing::{debug, error, trace, warn};

use super::WritePacketError;
use crate::task_pool::owner;

/// The most plain bytes that may wait in a connection's writer channel. A send
/// that would go past it fails with [`WritePacketError::QueueFull`] and stops
/// the writer task at once, which closes the connection. A bot writes a few
/// kB per second, so only a server that stopped reading for a long time, or a
/// flood of our own, gets here.
pub const WRITE_QUEUE_CAP: usize = 8 << 20;

/// Who put a message into the writer channel.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum WriteSource {
    /// Azalea's own send path (`RawConnection::write`, the send observers).
    #[default]
    Ecs,
    /// An attach proxy forwarding an attached client's packets
    /// (`RawConnection::write_forwarded`), or sending for the human through
    /// the send observer (`Origin::Proxy`, `RawConnection::write_from_proxy`).
    Forwarded,
    /// A writer outside the ECS (the immediate path).
    Immediate,
}

/// What a message carries besides its packets, seen by the [`EnqueueTap`] and
/// by an [`OutboundStage`].
///
/// `state` is the protocol state the packets were made for (serverbound ids
/// mean different packets in different states). The engine never reads
/// `tag`: it is for the writer's own bookkeeping (for example the tick and
/// grant generation a message was enqueued under). ECS writes carry `tag` 0.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Stamp {
    pub source: WriteSource,
    pub state: ConnectionProtocol,
    pub tag: u64,
}

impl Stamp {
    /// Azalea's own send path, in `state`.
    pub const fn ecs(state: ConnectionProtocol) -> Self {
        Self {
            source: WriteSource::Ecs,
            state,
            tag: 0,
        }
    }
    /// An attach proxy's forwarded packet, in `state`.
    pub const fn forwarded(state: ConnectionProtocol) -> Self {
        Self {
            source: WriteSource::Forwarded,
            state,
            tag: 0,
        }
    }
    /// A writer outside the ECS, in `state`, with its own `tag`.
    pub const fn immediate(state: ConnectionProtocol, tag: u64) -> Self {
        Self {
            source: WriteSource::Immediate,
            state,
            tag,
        }
    }
}

/// The packets of one message: plain encoded (packet id and body, as
/// `azalea_protocol::write::serialize_packet` makes them).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Packets {
    One(Box<[u8]>),
    /// Written together: no other message is written between them.
    Batch(Vec<Box<[u8]>>),
}

impl Packets {
    pub fn as_slice(&self) -> &[Box<[u8]>] {
        match self {
            Packets::One(p) => std::slice::from_ref(p),
            Packets::Batch(v) => v,
        }
    }

    fn bytes(&self) -> usize {
        self.as_slice().iter().map(|p| p.len()).sum()
    }
}

/// One message in the writer channel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Outgoing {
    pub stamp: Stamp,
    pub packets: Packets,
}

/// Sees every message at enqueue, in channel order, from every writer of the
/// connection ([`ConnectionWriter::set_enqueue_tap`]).
///
/// It runs inside the send, under the writer's order lock, on the sender's
/// thread (the ECS thread, or an IO thread for the immediate path). Rules:
/// - be quick;
/// - never send on the same connection (a deadlock on the order lock; caught by
///   a debug assertion);
/// - never take a lock that a sender may hold around its send, such as a grant
///   group's lock: the immediate path takes group locks, then sends (order
///   lock), while the ECS sends (order lock) and calls the tap, so a tap taking
///   a group lock deadlocks against it. Read a snapshot instead (for example
///   the grants of the tick, published before the tick's writes). Code that
///   takes such locks can check [`in_enqueue_tap`] in a debug assertion.
///
/// A panic in the tap goes up to the sender, like any panic in its code.
pub trait EnqueueTap: Send + Sync {
    fn on_enqueue(&self, stamp: &Stamp, packets: &[Box<[u8]>]);
}

/// A step in the writer task between the channel and the encoder
/// ([`ConnectionWriter::set_stage`]). It may pass a message on (push it to
/// `out`), hold it (keep it and push it later) or drop it. Messages pushed to
/// `out` are encoded and written in the order pushed, before the next channel
/// message is taken.
///
/// It runs on a shared IO thread: it must be quick and never block. A
/// deadline is never dropped, but is moved to at least 2 ms after the last
/// wake, so a stage that falls behind keeps being woken and one whose
/// deadline is always "now" can't spin the task. A panic in any of its calls
/// (its drop included) is caught, reported to the task panic reporter, and
/// stops the writer; the connection then closes with reason "the outbound
/// stage panicked".
pub trait OutboundStage: Send {
    /// A message taken off the channel.
    fn on_message(&mut self, msg: Outgoing, out: &mut Vec<Outgoing>);
    /// Called on [`ConnectionWriter::wake_stage`] and when
    /// [`Self::next_deadline`] has passed.
    fn on_wake(&mut self, _now: Instant, _out: &mut Vec<Outgoing>) {}
    /// When the stage wants [`Self::on_wake`] at the latest (a hold's cap).
    fn next_deadline(&self) -> Option<Instant> {
        None
    }
    /// The stage is being replaced or removed: push what it still holds, if
    /// it should go out.
    fn finish(&mut self, _out: &mut Vec<Outgoing>) {}
}

thread_local! {
    static IN_TAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread is inside an [`EnqueueTap::on_enqueue`] call (for
/// debug assertions in code the tap must never reach, like taking a grant
/// group's lock).
pub fn in_enqueue_tap() -> bool {
    IN_TAP.with(std::cell::Cell::get)
}

pub(crate) enum WriterMsg {
    Out(Outgoing, usize),
    Compression(Option<u32>),
    Encryption(Box<Aes128CfbEnc>),
    Stage(Option<Box<dyn OutboundStage>>),
    Wake,
}

impl fmt::Debug for WriterMsg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriterMsg::Out(o, n) => f.debug_tuple("Out").field(o).field(n).finish(),
            WriterMsg::Compression(t) => f.debug_tuple("Compression").field(t).finish(),
            WriterMsg::Encryption(_) => f.write_str("Encryption"),
            WriterMsg::Stage(s) => f.debug_tuple("Stage").field(&s.is_some()).finish(),
            WriterMsg::Wake => f.write_str("Wake"),
        }
    }
}

struct Shared {
    /// Held across the tap and the channel send, so the tap's order is the
    /// channel's order.
    order: Mutex<()>,
    tap: RwLock<Option<Arc<dyn EnqueueTap>>>,
    /// Plain bytes in the channel, not yet taken by the task.
    queued: AtomicUsize,
    queue_cap: usize,
    aborted: AtomicBool,
    abort_reason: Mutex<Option<String>>,
    abort: Notify,
}

/// A handle to a connection's writer channel: `Clone + Send + Sync`, usable
/// from any thread. Valid for one connection only; once its writer stopped,
/// or the dropped connection's writer task has been dropped by the executor
/// (at once, or after the poll it is in), every send fails with
/// [`WritePacketError::Closed`]; a send in that short window is lost with the
/// connection. The writer task ends once every handle is
/// dropped and the channel is written out (or when the connection drops the
/// task).
#[derive(Clone)]
pub struct ConnectionWriter {
    tx: mpsc::UnboundedSender<WriterMsg>,
    shared: Arc<Shared>,
}

impl fmt::Debug for ConnectionWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionWriter")
            .field("queued", &self.queued_bytes())
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl ConnectionWriter {
    /// Queue one plain encoded packet.
    pub fn send(&self, stamp: Stamp, packet: Box<[u8]>) -> Result<(), WritePacketError> {
        self.enqueue(Outgoing {
            stamp,
            packets: Packets::One(packet),
        })
    }

    /// Queue packets that go on the wire together, nothing between them.
    pub fn send_batch(
        &self,
        stamp: Stamp,
        packets: Vec<Box<[u8]>>,
    ) -> Result<(), WritePacketError> {
        self.enqueue(Outgoing {
            stamp,
            packets: Packets::Batch(packets),
        })
    }

    fn enqueue(&self, out: Outgoing) -> Result<(), WritePacketError> {
        let s = &*self.shared;
        let bytes = out.packets.bytes();
        debug_assert!(
            !in_enqueue_tap(),
            "an enqueue tap sent on a connection (it would deadlock)"
        );
        let _order = s.order.lock();
        if s.aborted.load(Ordering::Acquire) || self.tx.is_closed() {
            return Err(WritePacketError::Closed);
        }
        let queued = s.queued.fetch_add(bytes, Ordering::AcqRel) + bytes;
        if queued > s.queue_cap {
            s.queued.fetch_sub(bytes, Ordering::AcqRel);
            self.abort(format!(
                "write queue over cap ({queued} bytes, cap {})",
                s.queue_cap
            ));
            return Err(WritePacketError::QueueFull);
        }
        // the bytes come off again unless the message reaches the channel
        // (a send that fails, or a tap that panics)
        struct Undo<'a>(&'a AtomicUsize, usize);
        impl Drop for Undo<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(self.1, Ordering::AcqRel);
            }
        }
        let undo = Undo(&s.queued, bytes);
        if let Some(tap) = &*s.tap.read() {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    IN_TAP.with(|t| t.set(false));
                }
            }
            IN_TAP.with(|t| t.set(true));
            let _reset = Reset;
            tap.on_enqueue(&out.stamp, out.packets.as_slice());
        }
        self.tx
            .send(WriterMsg::Out(out, bytes))
            .map_err(|_| WritePacketError::Closed)?;
        std::mem::forget(undo);
        Ok(())
    }

    fn control(&self, msg: WriterMsg) -> Result<(), WritePacketError> {
        let s = &*self.shared;
        debug_assert!(
            !in_enqueue_tap(),
            "an enqueue tap sent on a connection (it would deadlock)"
        );
        let _order = s.order.lock();
        self.tx.send(msg).map_err(|_| WritePacketError::Closed)
    }

    pub(crate) fn set_compression_threshold(
        &self,
        threshold: Option<u32>,
    ) -> Result<(), WritePacketError> {
        self.control(WriterMsg::Compression(threshold))
    }

    pub(crate) fn set_encryption(&self, cipher: Aes128CfbEnc) -> Result<(), WritePacketError> {
        self.control(WriterMsg::Encryption(Box::new(cipher)))
    }

    /// Set (or remove) the tap that sees every message at enqueue.
    pub fn set_enqueue_tap(&self, tap: Option<Arc<dyn EnqueueTap>>) {
        // under the order lock, so no send is between its tap and its channel
        // send while the tap changes
        let _order = self.shared.order.lock();
        *self.shared.tap.write() = tap;
    }

    /// Install (or remove) the writer task's stage. Ordered: messages queued
    /// before this call don't go through the new stage. The old stage's
    /// [`OutboundStage::finish`] runs first.
    pub fn set_stage(&self, stage: Option<Box<dyn OutboundStage>>) -> Result<(), WritePacketError> {
        self.control(WriterMsg::Stage(stage))
    }

    /// Run the stage's [`OutboundStage::on_wake`] once all messages queued
    /// before this call have been taken.
    pub fn wake_stage(&self) -> Result<(), WritePacketError> {
        self.control(WriterMsg::Wake)
    }

    /// Plain bytes queued and not yet taken by the writer task.
    pub fn queued_bytes(&self) -> usize {
        self.shared.queued.load(Ordering::Acquire)
    }

    /// Whether sends fail now (the connection is gone or its writer stopped).
    pub fn is_closed(&self) -> bool {
        self.shared.aborted.load(Ordering::Acquire) || self.tx.is_closed()
    }

    /// Stop the writer task at once (even inside a write); the connection
    /// closes with `reason` at the next ECS update. The first reason stays.
    pub(crate) fn abort(&self, reason: String) {
        Self::abort_shared(&self.shared, reason);
    }

    fn abort_shared(s: &Shared, reason: String) {
        {
            let mut r = s.abort_reason.lock();
            if r.is_none() {
                warn!("stopping the packet writer: {reason}");
                *r = Some(reason);
            }
        }
        s.aborted.store(true, Ordering::Release);
        s.abort.notify_one();
    }

    /// Why the writer was stopped, if [`Self::abort`] stopped it.
    pub fn abort_reason(&self) -> Option<String> {
        self.shared.abort_reason.lock().clone()
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WriterConfig {
    pub queue_cap: usize,
    pub write_cap: Duration,
}

impl Default for WriterConfig {
    fn default() -> Self {
        Self {
            queue_cap: WRITE_QUEUE_CAP,
            write_cap: crate::task_pool::owner::WRITE_CAP,
        }
    }
}

/// A writer handle and the task future that owns `write_half`. Spawn the
/// future (on the IO pool, inside `async_compat`).
pub(crate) fn writer<W: AsyncWrite + Unpin + Send + 'static>(
    write_half: W,
    config: WriterConfig,
) -> (ConnectionWriter, impl Future<Output = ()> + Send + 'static) {
    let (tx, rx) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        order: Mutex::new(()),
        tap: RwLock::new(None),
        queued: AtomicUsize::new(0),
        queue_cap: config.queue_cap,
        aborted: AtomicBool::new(false),
        abort_reason: Mutex::new(None),
        abort: Notify::new(),
    });
    let handle = ConnectionWriter {
        tx,
        shared: shared.clone(),
    };
    (handle, write_task(rx, write_half, shared, config.write_cap))
}

/// The soonest a stage is woken again after a wake.
const MIN_REWAKE: Duration = Duration::from_millis(2);

/// A panic in the stage (integration code): reported with the owner, and the
/// writer stops with the reason, which closes the connection.
fn stage_panicked(shared: &Shared, payload: &(dyn std::any::Any + Send)) {
    owner::report_caught_panic(payload);
    let reason = format!(
        "the outbound stage panicked: {}",
        owner::panic_message(payload)
    );
    error!("{reason}");
    ConnectionWriter::abort_shared(shared, reason);
}

enum Next {
    Msg(WriterMsg),
    Deadline,
    Stop,
}

async fn write_task<W: AsyncWrite + Unpin>(
    mut rx: mpsc::UnboundedReceiver<WriterMsg>,
    mut write_half: W,
    shared: Arc<Shared>,
    cap: Duration,
) {
    let mut threshold: Option<u32> = None;
    let mut cipher: Option<Aes128CfbEnc> = None;
    let mut stage: Option<Box<dyn OutboundStage>> = None;
    let mut out: Vec<Outgoing> = Vec::new();
    let mut batch_buf: Vec<u8> = Vec::new();
    // when the stage was last woken: a deadline not later than this is
    // ignored, so a stage that doesn't move its deadline can't spin the task
    let mut woke_at: Option<Instant> = None;
    let mut warned_stuck_deadline = false;

    'run: loop {
        if shared.aborted.load(Ordering::Acquire) {
            break;
        }
        let deadline = match std::panic::catch_unwind(AssertUnwindSafe(|| {
            stage.as_ref().and_then(|s| s.next_deadline())
        })) {
            Ok(d) => d,
            Err(payload) => {
                stage_panicked(&shared, &*payload);
                break;
            }
        };
        // never dropped, but never sooner than MIN_REWAKE after the last
        // wake: a stage that falls behind keeps its wakes, one whose
        // deadline is always "now" can't spin the task
        let deadline = match (deadline, woke_at) {
            (Some(d), Some(w)) if d < w + MIN_REWAKE => {
                if !warned_stuck_deadline {
                    debug!(
                        "an outbound stage deadline is clamped to {MIN_REWAKE:?} after its last wake"
                    );
                    warned_stuck_deadline = true;
                }
                Some(w + MIN_REWAKE)
            }
            (d, _) => d,
        };
        let next = future::or(
            async {
                match rx.recv().await {
                    Some(m) => Next::Msg(m),
                    None => Next::Stop,
                }
            },
            future::or(
                async {
                    shared.abort.notified().await;
                    Next::Stop
                },
                async {
                    match deadline {
                        Some(d) => {
                            tokio::time::sleep_until(d.into()).await;
                            Next::Deadline
                        }
                        None => std::future::pending().await,
                    }
                },
            ),
        )
        .await;
        // the stage is integration code: a panic in it is ours, not the
        // server's; caught, reported, and the writer stops with the reason
        let staged = std::panic::catch_unwind(AssertUnwindSafe(|| match next {
            Next::Stop => Err(()),
            Next::Deadline | Next::Msg(WriterMsg::Wake) => {
                if let Some(s) = &mut stage {
                    let now = Instant::now();
                    s.on_wake(now, &mut out);
                    woke_at = Some(now);
                }
                Ok(())
            }
            Next::Msg(WriterMsg::Out(o, bytes)) => {
                shared.queued.fetch_sub(bytes, Ordering::AcqRel);
                match &mut stage {
                    Some(s) => s.on_message(o, &mut out),
                    None => out.push(o),
                }
                Ok(())
            }
            Next::Msg(WriterMsg::Compression(t)) => {
                trace!("writer: compression threshold {t:?}");
                threshold = t;
                Ok(())
            }
            Next::Msg(WriterMsg::Encryption(c)) => {
                trace!("writer: encryption on");
                cipher = Some(*c);
                Ok(())
            }
            Next::Msg(WriterMsg::Stage(new)) => {
                if let Some(mut old) = stage.take() {
                    old.finish(&mut out);
                }
                stage = new;
                woke_at = None;
                warned_stuck_deadline = false;
                Ok(())
            }
        }));
        match staged {
            Ok(Ok(())) => {}
            Ok(Err(())) => break,
            Err(payload) => {
                stage_panicked(&shared, &*payload);
                break;
            }
        }

        for o in out.drain(..) {
            let bytes = match &o.packets {
                Packets::One(p) => {
                    azalea_protocol::write::encode_to_network_packet(p, threshold, &mut cipher)
                }
                Packets::Batch(ps) => {
                    batch_buf.clear();
                    for p in ps {
                        batch_buf.extend_from_slice(
                            &azalea_protocol::write::encode_to_network_packet(
                                p,
                                threshold,
                                &mut cipher,
                            ),
                        );
                    }
                    std::mem::take(&mut batch_buf)
                }
            };
            let res = future::or(
                async { Some(tokio::time::timeout(cap, write_half.write_all(&bytes)).await) },
                async {
                    shared.abort.notified().await;
                    None
                },
            )
            .await;
            match res {
                Some(Ok(Ok(()))) => {}
                Some(Ok(Err(e))) => {
                    debug!("Error writing packet to server: {e}");
                    break 'run;
                }
                Some(Err(_)) => {
                    warn!("Writing a packet to the server took longer than {cap:?}");
                    break 'run;
                }
                None => break 'run,
            }
            if matches!(o.packets, Packets::Batch(_)) {
                // keep the buffer's allocation for the next batch
                batch_buf = bytes;
            }
        }
    }

    // the stage's own drop is integration code too
    if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(stage))) {
        stage_panicked(&shared, &*payload);
    }
    // once the task is gone, sends fail
    shared.aborted.store(true, Ordering::Release);
    trace!("write task is done");
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io::Cursor,
        sync::{Arc, Mutex as StdMutex},
        time::{Duration, Instant},
    };

    use azalea_protocol::read::read_raw_packet_from_buffer;
    use tokio::{
        io::AsyncReadExt,
        net::{TcpListener, TcpStream, tcp::OwnedReadHalf},
        runtime::Runtime,
    };

    use super::*;

    const KEY: [u8; 16] = [7; 16];

    pub(crate) fn rt() -> Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    pub(crate) async fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        (client, server)
    }

    /// A packet whose bytes say who sent it: `[id, a, b]` plus `pad` bytes.
    fn pkt(id: u8, a: u8, b: u8, pad: usize) -> Box<[u8]> {
        let mut v = vec![id, a, b];
        v.resize(3 + pad, 0x55);
        v.into_boxed_slice()
    }

    /// Split plain frames (no compression, no encryption).
    fn split_plain(bytes: Vec<u8>) -> Vec<Box<[u8]>> {
        let mut buf = Cursor::new(bytes);
        let mut out = Vec::new();
        while let Some(f) = read_raw_packet_from_buffer::<OwnedReadHalf>(&mut buf, None).unwrap() {
            out.push(f);
        }
        out
    }

    fn start(rt: &Runtime, write: impl AsyncWrite + Unpin + Send + 'static) -> ConnectionWriter {
        let (w, task) = writer(write, WriterConfig::default());
        rt.spawn(task);
        w
    }

    #[test]
    fn compression_and_encryption_apply_in_channel_order() {
        let rt = rt();
        let (client, mut server) = rt.block_on(pair());
        let (_r, write) = client.into_split();
        let w = start(&rt, write);
        let p1 = pkt(1, 0, 0, 40);
        let p2 = pkt(2, 0, 0, 400);
        let p3 = pkt(3, 0, 0, 400);
        let p4 = pkt(4, 0, 0, 2);
        w.send(Stamp::ecs(ConnectionProtocol::Game), p1.clone())
            .unwrap();
        w.set_compression_threshold(Some(256)).unwrap();
        w.send(Stamp::ecs(ConnectionProtocol::Game), p2.clone())
            .unwrap();
        let (enc, _) = azalea_crypto::create_cipher(&KEY);
        w.set_encryption(enc).unwrap();
        w.send(Stamp::ecs(ConnectionProtocol::Game), p3.clone())
            .unwrap();
        w.send(Stamp::forwarded(ConnectionProtocol::Game), p4.clone())
            .unwrap();
        drop(w);
        let mut all = Vec::new();
        rt.block_on(server.read_to_end(&mut all)).unwrap();

        let mut buf = Cursor::new(all);
        let f1 = read_raw_packet_from_buffer::<OwnedReadHalf>(&mut buf, None)
            .unwrap()
            .unwrap();
        assert_eq!(f1, p1, "first packet plain, uncompressed");
        let f2 = read_raw_packet_from_buffer::<OwnedReadHalf>(&mut buf, Some(256))
            .unwrap()
            .unwrap();
        assert_eq!(f2, p2, "second packet compressed");
        // everything after is encrypted
        let start = buf.position() as usize;
        let (_, mut dec) = azalea_crypto::create_cipher(&KEY);
        let mut rest = buf.get_ref()[start..].to_vec();
        azalea_crypto::decrypt_packet(&mut dec, &mut rest);
        let mut buf = Cursor::new(rest);
        let f3 = read_raw_packet_from_buffer::<OwnedReadHalf>(&mut buf, Some(256))
            .unwrap()
            .unwrap();
        let f4 = read_raw_packet_from_buffer::<OwnedReadHalf>(&mut buf, Some(256))
            .unwrap()
            .unwrap();
        assert_eq!((f3, f4), (p3, p4));
        assert_eq!(buf.position() as usize, buf.get_ref().len());
    }

    #[derive(Default)]
    struct RecordTap(StdMutex<Vec<(Stamp, Vec<Box<[u8]>>)>>);
    impl EnqueueTap for RecordTap {
        fn on_enqueue(&self, stamp: &Stamp, packets: &[Box<[u8]>]) {
            self.0.lock().unwrap().push((*stamp, packets.to_vec()));
        }
    }

    #[test]
    fn batches_stay_whole_and_the_tap_sees_wire_order() {
        let rt = rt();
        let (client, mut server) = rt.block_on(pair());
        let (_r, write) = client.into_split();
        let w = start(&rt, write);
        let tap = Arc::new(RecordTap::default());
        w.set_enqueue_tap(Some(tap.clone()));
        let threads: Vec<_> = (0..4u8)
            .map(|t| {
                let w = w.clone();
                std::thread::spawn(move || {
                    for k in 0..200u8 {
                        let stamp =
                            Stamp::immediate(ConnectionProtocol::Game, (t as u64) << 8 | k as u64);
                        if k % 2 == 0 {
                            w.send_batch(stamp, (0..3).map(|j| pkt(t, k, j, 30)).collect())
                                .unwrap();
                        } else {
                            w.send(stamp, pkt(t, k, 0, 30)).unwrap();
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        drop(w);
        let mut all = Vec::new();
        rt.block_on(server.read_to_end(&mut all)).unwrap();
        let frames = split_plain(all);
        let tapped: Vec<Box<[u8]>> = tap
            .0
            .lock()
            .unwrap()
            .iter()
            .flat_map(|(_, p)| p.clone())
            .collect();
        assert_eq!(frames.len(), 4 * (100 * 3 + 100));
        assert_eq!(frames, tapped, "the tap's order is the wire's order");
        // each batch is contiguous
        let mut i = 0;
        while i < frames.len() {
            let (t, k) = (frames[i][0], frames[i][1]);
            if k % 2 == 0 {
                for j in 0..3 {
                    assert_eq!(&frames[i + j][..3], &[t, k, j as u8], "batch split at {i}");
                }
                i += 3;
            } else {
                i += 1;
            }
        }
        // the stamps the tap saw are the ones sent
        assert!(
            tap.0
                .lock()
                .unwrap()
                .iter()
                .all(|(s, p)| s.source == WriteSource::Immediate
                    && s.tag == ((p[0][0] as u64) << 8 | p[0][1] as u64))
        );
    }

    /// Holds packets with id 9 until woken (or until its deadline, if set).
    struct HoldNines {
        held: Vec<Outgoing>,
        deadline: Option<Instant>,
        hold_for: Option<Duration>,
    }
    impl OutboundStage for HoldNines {
        fn on_message(&mut self, msg: Outgoing, out: &mut Vec<Outgoing>) {
            if msg.packets.as_slice()[0][0] == 9 {
                if let Some(d) = self.hold_for {
                    self.deadline.get_or_insert(Instant::now() + d);
                }
                self.held.push(msg);
            } else {
                out.push(msg);
            }
        }
        fn on_wake(&mut self, _now: Instant, out: &mut Vec<Outgoing>) {
            self.deadline = None;
            out.append(&mut self.held);
        }
        fn next_deadline(&self) -> Option<Instant> {
            self.deadline
        }
        fn finish(&mut self, out: &mut Vec<Outgoing>) {
            out.append(&mut self.held);
        }
    }

    async fn read_frames(server: &mut TcpStream, n: usize, within: Duration) -> Vec<Box<[u8]>> {
        let mut buf = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let end = tokio::time::Instant::now() + within;
        let mut chunk = [0u8; 4096];
        while out.len() < n {
            while let Some(f) =
                read_raw_packet_from_buffer::<OwnedReadHalf>(&mut buf, None).unwrap()
            {
                out.push(f);
            }
            if out.len() >= n {
                break;
            }
            match tokio::time::timeout_at(end, server.read(&mut chunk)).await {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(k)) => buf.get_mut().extend_from_slice(&chunk[..k]),
                Ok(Err(e)) => panic!("{e}"),
            }
        }
        out
    }

    #[test]
    fn a_stage_holds_and_releases_on_wake_and_on_its_deadline() {
        let rt = rt();
        let (client, mut server) = rt.block_on(pair());
        let (_r, write) = client.into_split();
        let w = start(&rt, write);
        w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(9, 0, 0, 0))
            .unwrap();
        w.set_stage(Some(Box::new(HoldNines {
            held: Vec::new(),
            deadline: None,
            hold_for: None,
        })))
        .unwrap();
        w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(9, 1, 0, 0))
            .unwrap();
        w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(1, 2, 0, 0))
            .unwrap();
        let got = rt.block_on(read_frames(&mut server, 2, Duration::from_secs(5)));
        // the 9 queued before the stage passed; the later 9 is held
        assert_eq!(got, vec![pkt(9, 0, 0, 0), pkt(1, 2, 0, 0)]);
        let got = rt.block_on(read_frames(&mut server, 1, Duration::from_millis(100)));
        assert!(got.is_empty(), "the held packet went out: {got:?}");
        w.wake_stage().unwrap();
        let got = rt.block_on(read_frames(&mut server, 1, Duration::from_secs(2)));
        assert_eq!(got, vec![pkt(9, 1, 0, 0)]);

        // a held message goes out at the stage's deadline without a wake
        w.set_stage(Some(Box::new(HoldNines {
            held: Vec::new(),
            deadline: None,
            hold_for: Some(Duration::from_millis(150)),
        })))
        .unwrap();
        let t0 = Instant::now();
        w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(9, 3, 0, 0))
            .unwrap();
        let got = rt.block_on(read_frames(&mut server, 1, Duration::from_secs(2)));
        assert_eq!(got, vec![pkt(9, 3, 0, 0)]);
        let waited = t0.elapsed();
        assert!(waited >= Duration::from_millis(140), "{waited:?}");

        // replacing the stage releases what it holds (finish)
        w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(9, 4, 0, 0))
            .unwrap();
        w.set_stage(None).unwrap();
        let got = rt.block_on(read_frames(&mut server, 1, Duration::from_secs(1)));
        assert_eq!(got, vec![pkt(9, 4, 0, 0)]);
    }

    #[test]
    fn the_queue_cap_stops_the_writer_inside_a_blocked_write() {
        let _lock = crate::test_utils::tracing::init_expecting_errors();
        let rt = rt();
        let (client, _server) = rt.block_on(pair());
        let (_r, write) = client.into_split();
        let (w, task) = writer(
            write,
            WriterConfig {
                queue_cap: 1 << 20,
                write_cap: Duration::from_secs(60),
            },
        );
        let task = rt.spawn(task);
        // the server never reads: the kernel buffers fill, the write blocks,
        // then the queue fills
        let t0 = Instant::now();
        let mut full = false;
        for _ in 0..4000 {
            match w.send(
                Stamp::ecs(ConnectionProtocol::Game),
                vec![0u8; 64 << 10].into_boxed_slice(),
            ) {
                Ok(()) => {}
                Err(WritePacketError::QueueFull) => {
                    full = true;
                    break;
                }
                Err(e) => panic!("{e}"),
            }
            if w.queued_bytes() > (1 << 20) - (64 << 10) {
                // let the task block in its write before the last sends
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        assert!(full, "the queue never filled");
        // the task ends at once, though its write is still blocked
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), task).await })
            .expect("writer task still running after the queue cap")
            .unwrap();
        assert!(t0.elapsed() < Duration::from_secs(30));
        assert!(w.is_closed());
        assert!(w.abort_reason().unwrap().contains("write queue over cap"));
        assert!(matches!(
            w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(1, 0, 0, 0)),
            Err(WritePacketError::Closed)
        ));
    }

    #[test]
    fn sends_fail_once_the_task_is_gone() {
        let rt = rt();
        let (client, _server) = rt.block_on(pair());
        let (_r, write) = client.into_split();
        let (w, task) = writer(write, WriterConfig::default());
        // the connection drops its task: the channel's receiver goes with it
        drop(task);
        assert!(w.is_closed());
        assert!(matches!(
            w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(1, 0, 0, 0)),
            Err(WritePacketError::Closed)
        ));
        assert_eq!(w.queued_bytes(), 0);
    }

    struct PanicsOnMessage;
    impl OutboundStage for PanicsOnMessage {
        fn on_message(&mut self, _msg: Outgoing, _out: &mut Vec<Outgoing>) {
            panic!("injected stage panic");
        }
    }

    #[test]
    fn a_panicking_stage_stops_the_writer_with_its_reason() {
        let _lock = crate::test_utils::tracing::init_expecting_errors();
        let rt = rt();
        let (client, _server) = rt.block_on(pair());
        let (_r, write) = client.into_split();
        let (w, task) = writer(write, WriterConfig::default());
        let task = rt.spawn(task);
        w.set_stage(Some(Box::new(PanicsOnMessage))).unwrap();
        w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(1, 0, 0, 0))
            .unwrap();
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), task).await })
            .expect("writer task still running after its stage panicked")
            .expect("the panic is caught, not passed to the task");
        assert!(w.is_closed());
        let reason = w.abort_reason().unwrap();
        assert!(
            reason.contains("outbound stage panicked: injected stage panic"),
            "{reason}"
        );
    }

    /// A deadline that never moves.
    struct StuckDeadline(Instant, Arc<AtomicUsize>);
    impl OutboundStage for StuckDeadline {
        fn on_message(&mut self, msg: Outgoing, out: &mut Vec<Outgoing>) {
            out.push(msg);
        }
        fn on_wake(&mut self, _now: Instant, _out: &mut Vec<Outgoing>) {
            self.1.fetch_add(1, Ordering::SeqCst);
        }
        fn next_deadline(&self) -> Option<Instant> {
            Some(self.0)
        }
    }

    /// A deadline that is always "now".
    struct AlwaysNow(Arc<AtomicUsize>);
    impl OutboundStage for AlwaysNow {
        fn on_message(&mut self, msg: Outgoing, out: &mut Vec<Outgoing>) {
            out.push(msg);
        }
        fn on_wake(&mut self, _now: Instant, _out: &mut Vec<Outgoing>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn next_deadline(&self) -> Option<Instant> {
            Some(Instant::now())
        }
    }

    /// A fixed-rate stage (every 5 ms) that starts 1 s behind: each wake
    /// moves its deadline one period on, still in the past.
    struct FixedRate {
        next: Instant,
        wakes: Arc<AtomicUsize>,
    }
    impl OutboundStage for FixedRate {
        fn on_message(&mut self, msg: Outgoing, out: &mut Vec<Outgoing>) {
            out.push(msg);
        }
        fn on_wake(&mut self, _now: Instant, _out: &mut Vec<Outgoing>) {
            self.wakes.fetch_add(1, Ordering::SeqCst);
            self.next += Duration::from_millis(5);
        }
        fn next_deadline(&self) -> Option<Instant> {
            Some(self.next)
        }
    }

    /// Wakes counted over 200 ms, from the first wake.
    fn wakes_in_200ms(
        w: &ConnectionWriter,
        stage: Box<dyn OutboundStage>,
        wakes: &AtomicUsize,
    ) -> usize {
        w.set_stage(Some(stage)).unwrap();
        let t0 = Instant::now();
        while wakes.load(Ordering::SeqCst) == 0 && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let start = wakes.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(200));
        wakes.load(Ordering::SeqCst) - start
    }

    #[test]
    fn past_deadlines_are_clamped_not_dropped_and_never_spin() {
        let rt = rt();
        let (client, mut server) = rt.block_on(pair());
        let (_r, write) = client.into_split();
        let w = start(&rt, write);
        // at most one wake per MIN_REWAKE (2 ms): 100 in 200 ms
        for (name, stage, wakes) in [
            {
                let n = Arc::new(AtomicUsize::new(0));
                (
                    "stuck",
                    Box::new(StuckDeadline(Instant::now(), n.clone())) as Box<dyn OutboundStage>,
                    n,
                )
            },
            {
                let n = Arc::new(AtomicUsize::new(0));
                (
                    "always now",
                    Box::new(AlwaysNow(n.clone())) as Box<dyn OutboundStage>,
                    n,
                )
            },
        ] {
            let k = wakes_in_200ms(&w, stage, &wakes);
            assert!((1..=130).contains(&k), "{name}: {k} wakes in 200 ms");
        }
        // a fixed-rate stage that fell behind keeps being woken
        let n = Arc::new(AtomicUsize::new(0));
        let k = wakes_in_200ms(
            &w,
            Box::new(FixedRate {
                next: Instant::now() - Duration::from_secs(1),
                wakes: n.clone(),
            }),
            &n,
        );
        assert!((10..=130).contains(&k), "fixed rate: {k} wakes in 200 ms");
        // the writer still works
        w.set_stage(None).unwrap();
        w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(1, 0, 0, 0))
            .unwrap();
        let got = rt.block_on(read_frames(&mut server, 1, Duration::from_secs(2)));
        assert_eq!(got, vec![pkt(1, 0, 0, 0)]);
    }

    struct PanicsOnEnqueue;
    impl EnqueueTap for PanicsOnEnqueue {
        fn on_enqueue(&self, _stamp: &Stamp, _packets: &[Box<[u8]>]) {
            panic!("injected tap panic");
        }
    }

    #[test]
    fn a_panicking_tap_leaves_no_bytes_counted() {
        let rt = rt();
        let (client, _server) = rt.block_on(pair());
        let (_r, write) = client.into_split();
        let w = start(&rt, write);
        w.set_enqueue_tap(Some(Arc::new(PanicsOnEnqueue)));
        let r = std::panic::catch_unwind(AssertUnwindSafe(|| {
            w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(1, 0, 0, 100))
        }));
        assert!(r.is_err());
        assert_eq!(w.queued_bytes(), 0);
        assert!(!in_enqueue_tap());
    }

    struct SeesFlag(AtomicBool);
    impl EnqueueTap for SeesFlag {
        fn on_enqueue(&self, _stamp: &Stamp, _packets: &[Box<[u8]>]) {
            self.0.store(in_enqueue_tap(), Ordering::SeqCst);
        }
    }

    #[test]
    fn code_inside_the_tap_knows_it() {
        let rt = rt();
        let (client, _server) = rt.block_on(pair());
        let (_r, write) = client.into_split();
        let w = start(&rt, write);
        let tap = Arc::new(SeesFlag(AtomicBool::new(false)));
        w.set_enqueue_tap(Some(tap.clone()));
        assert!(!in_enqueue_tap());
        w.send(Stamp::ecs(ConnectionProtocol::Game), pkt(1, 0, 0, 0))
            .unwrap();
        assert!(tap.0.load(Ordering::SeqCst));
        assert!(!in_enqueue_tap(), "reset after the tap");
    }
}

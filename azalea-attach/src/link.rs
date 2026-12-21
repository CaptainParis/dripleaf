//! The client link on the bot thread: a non-blocking socket polled
//! from the proxy system. Outgoing frames wait raw (id and body) and are
//! compressed and encrypted only when they go to the socket, so unsent
//! frames can be dropped (a replay restart) without breaking the
//! cipher stream.

use std::{
    collections::VecDeque,
    io::{ErrorKind, Read, Write},
    sync::Arc,
    time::Instant,
};

use crate::{codec::CodecError, port::ClientLink};

/// What came from the socket in one poll.
#[derive(Debug, Default)]
pub struct Polled {
    pub frames: Vec<Box<[u8]>>,
    /// Bytes read from the socket.
    pub bytes: usize,
    /// The frames' bytes after inflation.
    pub inflated: usize,
    /// The peer closed, or the socket failed.
    pub closed: Option<String>,
}

pub struct Link {
    pub inner: ClientLink,
    /// Frames to send, raw.
    out: VecDeque<Arc<[u8]>>,
    out_bytes: usize,
    /// The frame being written, encoded, and how much of it went.
    wire: Vec<u8>,
    wire_pos: usize,
    /// Reusable buffer for non-blocking socket reads.
    read_buf: Box<[u8]>,
    /// The last time a write made progress (or nothing was pending).
    pub last_progress: Instant,
    /// Coordinate obfuscation toward this client, and the state it reads the
    /// frames in (the shift applies to play frames only).
    obf: Option<Obfuscation>,
}

struct Obfuscation {
    shift: crate::obf::Shift,
    play: bool,
    dropped: u64,
    broken: bool,
}

/// Bytes read from the socket per poll at most (flood bound per Update).
pub const READ_PER_POLL: usize = 256 * 1024;
/// Inflated bytes split into frames per poll: a poll stops splitting once
/// it reaches this, so one poll holds at most this plus one frame
/// ([`crate::codec::INFLATED_FRAME_CAP`]) whatever the client compressed.
pub const INFLATED_PER_POLL: usize = 4 << 20;
/// Frames split per poll at most: one over the flood cap is enough to end
/// the attach, and many tiny frames can't pile up either.
pub const FRAMES_PER_POLL: usize = crate::plugin::CLIENT_PACKETS_PER_S as usize + 1;

/// Encoded bytes gathered for one write of small frames
/// ([`Link::poll_write`]).
const COALESCED_WRITE: usize = 16 * 1024;

impl Link {
    pub fn new(inner: ClientLink) -> Self {
        Self {
            inner,
            out: VecDeque::new(),
            out_bytes: 0,
            wire: Vec::new(),
            wire_pos: 0,
            read_buf: vec![0u8; 16 * 1024].into_boxed_slice(),
            last_progress: Instant::now(),
            obf: None,
        }
    }

    /// Obfuscate the coordinates of everything sent from now on (the link
    /// is in configuration until its first `FinishConfiguration`, so set it
    /// when the link is made). `Off` clears it.
    pub fn set_obf(&mut self, mode: crate::obf::CoordObf) {
        self.obf = mode.shift().map(|shift| Obfuscation {
            shift,
            play: false,
            dropped: 0,
            broken: false,
        });
    }

    /// The shift that takes the client's coordinates back to real ones.
    pub fn obf_inverse(&self) -> Option<crate::obf::Shift> {
        self.obf.as_ref().map(|o| o.shift.inverse())
    }

    /// Frames dropped because they couldn't be rewritten.
    pub fn obf_dropped(&self) -> u64 {
        self.obf.as_ref().map_or(0, |o| o.dropped)
    }

    /// A position, login or respawn frame was dropped: the client's view
    /// no longer matches the stream, so it must be detached.
    pub fn obf_broken(&self) -> bool {
        self.obf.as_ref().is_some_and(|o| o.broken)
    }

    pub fn send_raw(&mut self, raw: Arc<[u8]>) {
        let raw = match &mut self.obf {
            None => raw,
            Some(o) => {
                let id = crate::ids::frame_id(&raw).map(|(id, _)| id);
                let was_play = o.play;
                // the state the client reads the frames after this one in
                match (was_play, id) {
                    (false, Some(crate::ids::config_cb::FINISH_CONFIGURATION)) => o.play = true,
                    (true, Some(crate::ids::game_cb::START_CONFIGURATION)) => o.play = false,
                    _ => {}
                }
                if was_play {
                    match o.shift.clientbound(&raw) {
                        Ok(None) => raw,
                        Ok(Some(r)) => r,
                        Err(_) => {
                            o.dropped += 1;
                            // a frame the client's view can't do without
                            o.broken |= matches!(
                                id,
                                Some(
                                    crate::ids::game_cb::PLAYER_POSITION
                                        | crate::ids::game_cb::LOGIN
                                        | crate::ids::game_cb::RESPAWN
                                )
                            );
                            return;
                        }
                    }
                } else {
                    raw
                }
            }
        };
        self.out_bytes += raw.len();
        self.out.push_back(raw);
    }

    /// Unsent bytes (raw frames waiting plus the encoded rest in flight).
    pub fn unsent(&self) -> usize {
        self.out_bytes + (self.wire.len() - self.wire_pos)
    }

    /// Frames not yet encoded.
    pub fn queued_frames(&self) -> usize {
        self.out.len()
    }

    /// Drop every frame not yet started (what is encoded for the write in
    /// flight finishes: the cipher has moved past it).
    pub fn drop_unsent(&mut self) {
        self.out.clear();
        self.out_bytes = 0;
    }

    /// Read what the socket has; split into frames, at most
    /// [`FRAMES_PER_POLL`] and about [`INFLATED_PER_POLL`] inflated bytes.
    /// A poll reads at most [`READ_PER_POLL`], and none while the codec
    /// already holds a largest frame's worth (`max_frame` + 3, ~2 MiB), so
    /// what waits unsplit is bounded by about 2.25 MiB; past that the
    /// client's sends back up into TCP.
    pub fn poll_read(&mut self) -> Result<Polled, CodecError> {
        let mut p = Polled::default();
        // enough buffered for the largest frame: read nothing more
        let full = self.inner.codec.max_frame + 3;
        while p.bytes < READ_PER_POLL && self.inner.codec.buffered() < full {
            match self.inner.stream.read(&mut self.read_buf) {
                Ok(0) => {
                    p.closed = Some("the client closed the connection".into());
                    break;
                }
                Ok(n) => {
                    p.bytes += n;
                    self.inner.codec.feed(&self.read_buf[..n]);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => {
                    p.closed = Some(format!("client socket: {e}"));
                    break;
                }
            }
        }
        while p.frames.len() < FRAMES_PER_POLL && p.inflated < INFLATED_PER_POLL {
            let Some(f) = self.inner.codec.next_frame()? else {
                break;
            };
            p.inflated += f.len();
            p.frames.push(f);
        }
        Ok(p)
    }

    /// Encode the next frames into `wire`, one after the other, until
    /// [`COALESCED_WRITE`] bytes are gathered or a large frame is next.
    /// `false` if no frame waits.
    ///
    /// Most frames are small (a tick's entity moves): gathered, they are one
    /// `write` to the socket and not one each.
    fn fill_wire(&mut self) -> bool {
        self.wire.clear();
        self.wire_pos = 0;
        let mut gathered = false;
        while self.wire.len() < COALESCED_WRITE {
            // a large frame isn't gathered behind others: it would be moved
            // to close the gap its prefix leaves
            if gathered
                && self
                    .out
                    .front()
                    .is_none_or(|raw| raw.len() > COALESCED_WRITE)
            {
                break;
            }
            let Some(raw) = self.out.pop_front() else {
                break;
            };
            self.out_bytes -= raw.len();
            let base = self.wire.len();
            let range = self.inner.codec.encode_into(&raw, &mut self.wire);
            if !gathered {
                self.wire_pos = range.start;
                gathered = true;
            } else if range.start > base {
                // the frame starts after the room left for its length:
                // moved down, it follows the frame before it
                let len = range.len();
                // `range` is within `wire`, as `encode_into` returned it
                self.wire.copy_within(range, base);
                self.wire.truncate(base + len);
            }
        }
        gathered
    }

    /// Write as much as the socket takes. `Err` on a socket error.
    pub fn poll_write(&mut self) -> Result<(), String> {
        loop {
            if self.wire_pos >= self.wire.len() && !self.fill_wire() {
                self.last_progress = Instant::now();
                return Ok(());
            }
            match self.inner.stream.write(&self.wire[self.wire_pos..]) {
                Ok(0) => return Err("client socket wrote 0 bytes".into()),
                Ok(n) => {
                    self.wire_pos += n;
                    self.last_progress = Instant::now();
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("client socket: {e}")),
            }
        }
    }

    /// Close the link after pushing what is pending (a final `Disconnect`),
    /// without blocking the caller (the bot thread, the owner's thread): one
    /// non-blocking write here; what the socket doesn't take now is encoded
    /// and written by a short-lived thread for at most `cap`, which then
    /// shuts the socket. Nothing is written on this link afterwards.
    pub fn close(&mut self, cap: std::time::Duration) {
        let _ = self.poll_write();
        if self.unsent() == 0 {
            let _ = self.inner.stream.shutdown(std::net::Shutdown::Both);
            return;
        }
        // the rest, encoded here (the cipher state is this link's)
        let mut rest = self.wire.split_off(self.wire_pos);
        self.wire.clear();
        self.wire_pos = 0;
        while let Some(raw) = self.out.pop_front() {
            rest.extend(self.inner.codec.encode(&raw));
        }
        self.out_bytes = 0;
        let Ok(mut stream) = self.inner.stream.try_clone() else {
            let _ = self.inner.stream.shutdown(std::net::Shutdown::Both);
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("attach-link-close".into())
            .spawn(move || {
                let t0 = Instant::now();
                let mut pos = 0;
                while pos < rest.len() && t0.elapsed() < cap {
                    match stream.write(&rest[pos..]) {
                        Ok(0) => break,
                        Ok(n) => pos += n,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Err(e) if e.kind() == ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let _ = stream.shutdown(std::net::Shutdown::Both);
            });
        if spawned.is_err() {
            let _ = self.inner.stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Close a link that waits in configuration with a `Disconnect` (the hold's
/// cap, when no bot app took the link).
pub fn refuse(link: ClientLink, text: &str) {
    use azalea::protocol::packets::config::{ClientboundConfigPacket, ClientboundDisconnect};
    let mut l = Link::new(link);
    let raw = azalea::protocol::write::serialize_packet(&ClientboundConfigPacket::Disconnect(
        ClientboundDisconnect {
            reason: text.into(),
        },
    ))
    .unwrap_or_default();
    l.send_raw(Arc::from(raw));
    l.close(CLOSE_CAP);
}

/// How long a closing link's last bytes (its `Disconnect`) may take.
pub const CLOSE_CAP: std::time::Duration = std::time::Duration::from_millis(500);

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        net::{TcpListener, TcpStream},
    };

    use super::*;
    use crate::codec::{FRAME_CAP, FrameCodec, INFLATED_FRAME_CAP};

    /// A link as the acceptor hands it over (compression on, the client
    /// caps), and the client's side of the socket with its codec.
    fn pair() -> (Link, TcpStream, FrameCodec) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (server, peer) = l.accept().unwrap();
        server.set_nonblocking(true).unwrap();
        let mut codec = FrameCodec::new(FRAME_CAP);
        codec.max_inflated = INFLATED_FRAME_CAP;
        codec.threshold = Some(256);
        let mut tx = FrameCodec::new(FRAME_CAP);
        tx.threshold = Some(256);
        let link = Link::new(ClientLink {
            stream: server,
            codec,
            peer,
            uuid: uuid::Uuid::nil(),
            name: "pilot".into(),
        });
        (link, client, tx)
    }

    /// Poll until `want` frames came or 5 s passed; every poll's inflated
    /// bytes must stay under the per-poll cap plus one frame.
    fn poll_all(link: &mut Link, want: usize) -> Result<Vec<Box<[u8]>>, CodecError> {
        let mut got = Vec::new();
        let t = Instant::now();
        while got.len() < want && t.elapsed() < std::time::Duration::from_secs(5) {
            let p = link.poll_read()?;
            assert!(
                p.inflated <= INFLATED_PER_POLL + INFLATED_FRAME_CAP,
                "one poll inflated {} bytes",
                p.inflated
            );
            assert_eq!(p.inflated, p.frames.iter().map(|f| f.len()).sum::<usize>());
            assert!(p.frames.len() <= FRAMES_PER_POLL);
            assert!(link.inner.codec.buffered() <= FRAME_CAP + 3 + READ_PER_POLL);
            got.extend(p.frames);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Ok(got)
    }

    /// 31 frames of ~8 KiB, each 8 MiB of zeros
    /// deflated, inflated to ~248 MiB in one poll on the bot thread. A
    /// frame declaring more than the cap is an error before inflating.
    #[test]
    fn an_inflation_bomb_is_refused_before_inflating() {
        let (mut link, mut client, _tx) = pair();
        let bomb = vec![0u8; 8 << 20];
        // the best level, as an attacker would: the codec's own is fast
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        std::io::Write::write_all(&mut z, &bomb).unwrap();
        let mut payload = Vec::new();
        azalea_buf::AzBufVar::azalea_write_var(&(bomb.len() as u32), &mut payload).unwrap();
        payload.extend(z.finish().unwrap());
        let mut frame = Vec::new();
        azalea_buf::AzBufVar::azalea_write_var(&(payload.len() as u32), &mut frame).unwrap();
        frame.extend(payload);
        let mut wire = Vec::new();
        for _ in 0..31 {
            wire.extend_from_slice(&frame);
        }
        assert!(wire.len() < 31 * 16 * 1024, "{} wire bytes", wire.len());
        client.write_all(&wire).unwrap();
        let r = poll_all(&mut link, 31);
        assert!(
            matches!(r, Err(CodecError::Compression(_))),
            "{:?}",
            r.map(|f| f.iter().map(|f| f.len()).sum::<usize>())
        );
    }

    /// Frames just under the cap arrive, all of them and in order, but one
    /// poll splits only about `INFLATED_PER_POLL` of them.
    #[test]
    fn inflated_bytes_per_poll_are_capped() {
        let (mut link, mut client, mut tx) = pair();
        let n = 40;
        let writer = std::thread::spawn(move || {
            for i in 0..n {
                let mut f = vec![0u8; INFLATED_FRAME_CAP - 16];
                f[0] = i as u8;
                client.write_all(&tx.encode(&f)).unwrap();
            }
            client
        });
        let got = poll_all(&mut link, n).unwrap();
        let _client = writer.join().unwrap();
        assert_eq!(got.len(), n);
        for (i, f) in got.iter().enumerate() {
            assert_eq!(f[0], i as u8);
        }
    }

    /// Closing a link to a client that
    /// doesn't read blocked the caller (the bot thread at a detach, the
    /// owner's thread at the hold cap) for up to 500 ms. Now the caller
    /// returns at once, the client still gets everything up to the
    /// `Disconnect` when it reads, and the socket is shut within the cap.
    #[test]
    fn closing_never_blocks_the_caller() {
        let (mut link, mut client, _tx) = pair();
        // more than the socket buffers take, then the final frame
        // incompressible (the link compresses)
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let big: Vec<u8> = (0..8 << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        let big: Arc<[u8]> = Arc::from(big);
        link.send_raw(big);
        let _ = link.poll_write();
        assert!(
            link.unsent() > 0,
            "the client doesn't read: some stays unsent"
        );
        link.send_raw(Arc::from(vec![0x1d, 0x00, 0x00]));
        let t = Instant::now();
        link.close(CLOSE_CAP);
        let took = t.elapsed();
        assert!(
            took < std::time::Duration::from_millis(50),
            "close took {took:?}"
        );
        // the client reads now: what the closer pushes, then the close
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let t = Instant::now();
        let mut buf = vec![0u8; 1 << 16];
        let mut n_total = 0usize;
        loop {
            match client.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n_total += n,
                Err(e) => panic!("{e} after {n_total} bytes"),
            }
        }
        assert!(n_total > 0);
        assert!(
            t.elapsed() < CLOSE_CAP + std::time::Duration::from_millis(500),
            "closed within the cap: {:?}",
            t.elapsed()
        );
    }

    /// Small frames are gathered into one buffer for the socket, each right
    /// after the one before it, and a large frame goes by itself. The client
    /// reads every frame, in order, with or without encryption.
    #[test]
    fn small_frames_are_gathered_for_one_write() {
        for encrypted in [false, true] {
            let (mut link, mut client, _tx) = pair();
            let mut rx = FrameCodec::new(FRAME_CAP);
            rx.threshold = Some(256);
            if encrypted {
                let key = [7u8; 16];
                link.inner.codec.enable_encryption(&key);
                rx.enable_encryption(&key);
            }
            // small frames below and above the compression threshold, then
            // a large one, then small ones again
            let mut frames: Vec<Arc<[u8]>> = (0..40u8)
                .map(|i| Arc::from(vec![i; 3 + usize::from(i) * 9]))
                .collect();
            frames.push(Arc::from(vec![0x55; 3 * COALESCED_WRITE]));
            frames.extend((0..5u8).map(|i| Arc::from(vec![0x70 + i; 4])));
            for frame in &frames {
                link.send_raw(frame.clone());
            }

            assert!(link.fill_wire());
            assert_eq!(
                link.queued_frames(),
                6,
                "the 40 small frames are one buffer"
            );
            link.poll_write().unwrap();
            assert_eq!(link.unsent(), 0);

            client
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut got: Vec<Box<[u8]>> = Vec::new();
            let mut buf = vec![0u8; 1 << 16];
            while got.len() < frames.len() {
                let n = client.read(&mut buf).unwrap();
                assert!(n > 0, "closed after {} frames", got.len());
                rx.feed(&buf[..n]);
                while let Some(frame) = rx.next_frame().unwrap() {
                    got.push(frame);
                }
            }
            for (got, sent) in got.iter().zip(&frames) {
                assert_eq!(**got, **sent);
            }
        }
    }

    /// Many tiny frames: at most `FRAMES_PER_POLL` per poll.
    #[test]
    fn frames_per_poll_are_capped() {
        let (mut link, mut client, mut tx) = pair();
        let mut wire = Vec::new();
        for _ in 0..5000 {
            wire.extend(tx.encode(&[0x1a, 0x00]));
        }
        client.write_all(&wire).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let p = link.poll_read().unwrap();
        assert_eq!(p.frames.len(), FRAMES_PER_POLL);
        assert_eq!(
            poll_all(&mut link, 5000 - FRAMES_PER_POLL).unwrap().len(),
            5000 - FRAMES_PER_POLL
        );
    }

    /// A frame the obfuscation can't rewrite is dropped; one the client's
    /// view can't do without breaks the link.
    #[test]
    fn a_dropped_position_login_or_respawn_breaks_the_link() {
        use crate::ids::game_cb;
        let finish = crate::plugin::raw_of(
            &azalea::protocol::packets::config::ClientboundConfigPacket::FinishConfiguration(
                azalea::protocol::packets::config::ClientboundFinishConfiguration,
            ),
        );
        for (id, essential) in [
            (game_cb::PLAYER_POSITION, true),
            (game_cb::LOGIN, true),
            (game_cb::RESPAWN, true),
            (game_cb::BLOCK_UPDATE, false),
        ] {
            let (mut link, _client, _tx) = pair();
            link.set_obf(crate::obf::CoordObf::constant(1600, 0).unwrap());
            link.send_raw(finish.clone());
            assert!(!link.obf_broken());
            // too short to decode
            link.send_raw(Arc::from(vec![id as u8, 0xff]));
            assert_eq!(link.obf_dropped(), 1, "{id:#x}");
            assert_eq!(link.obf_broken(), essential, "{id:#x}");
        }
    }
}

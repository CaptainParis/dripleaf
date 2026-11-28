//! The client link's frame codec: length prefix,
//! compression and AES-CFB8 encryption, from azalea-protocol's public frame
//! functions and azalea-crypto. One codec value carries the whole state, so
//! the acceptor (async, pre-auth) and the bot thread (after the handoff)
//! use the same code, and handing a link over moves every byte and cipher
//! state with it.
//!
//! Nothing here records into Azalea's decode error counters: those count
//! the bot's server link, and a client's garbage must not show there.

use std::io::Cursor;

use azalea_crypto::{Aes128CfbDec, Aes128CfbEnc};
use azalea_protocol::{
    packets::ProtocolPacket,
    read::compression_decoder,
    write::{encode_to_network_packet, serialize_packet},
};

/// Pre-auth frames (handshake, hello, key response, login acknowledged)
/// are at most this long; a longer length prefix closes the socket.
pub const PRE_AUTH_FRAME_CAP: usize = 4096;
/// After the handoff: vanilla's frame limit (a 21-bit length).
pub const FRAME_CAP: usize = (1 << 21) - 1;
/// A client's frame after inflation, at most (after the handoff). The
/// largest legitimate serverbound 1.21.4 packet is a container click or
/// creative slot whose item stack carries NBT up to the server's 2 MiB
/// network NBT accounter; vanilla's own 8 MiB inflation limit is the
/// clientbound one (chunks, registries), and with it ~8 KiB of zeros
/// inflate to 8 MiB on the bot thread.
///
/// Equal to the flood cap (`plugin::CLIENT_BYTES_PER_S`, counted over the
/// inflated bytes) on purpose: a frame at the cap fits a second's budget on
/// its own (the check is "over"), and a client sending more than that in a
/// second is a flood whatever its frames. A cap below the flood cap would
/// refuse legitimate item stacks between the two; one above it could never
/// pass the flood check anyway.
pub const INFLATED_FRAME_CAP: usize = 2 << 20;
/// Azalea's (and vanilla's) inflation limit: what a codec reading
/// clientbound frames (a test client) allows.
pub const CLIENTBOUND_INFLATED_CAP: usize = 8 << 20;

#[derive(Debug, PartialEq, Eq)]
pub enum CodecError {
    /// A length prefix wider than 3 bytes or over the cap.
    FrameLength,
    /// Compressed data that doesn't inflate to its declared size, or a
    /// declared size out of bounds.
    Compression(String),
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CodecError::FrameLength => write!(f, "bad frame length"),
            CodecError::Compression(e) => write!(f, "bad compressed frame: {e}"),
        }
    }
}

/// Codec state of one direction pair.
pub struct FrameCodec {
    pub threshold: Option<u32>,
    enc: Option<Aes128CfbEnc>,
    dec: Option<Aes128CfbDec>,
    /// Bytes received and decrypted, not yet split into frames.
    buffer: Vec<u8>,
    /// Read position in `buffer`.
    pos: usize,
    pub max_frame: usize,
    /// A compressed frame's declared inflated size at most; a larger one is
    /// an error before anything is inflated.
    pub max_inflated: usize,
}

impl Default for FrameCodec {
    /// The acceptor's pre-auth codec: frames of at most 4 KiB, inflated too.
    fn default() -> Self {
        Self {
            max_inflated: PRE_AUTH_FRAME_CAP,
            ..Self::new(PRE_AUTH_FRAME_CAP)
        }
    }
}

impl FrameCodec {
    /// Frames of at most `max_frame` on the wire, inflating to at most
    /// [`CLIENTBOUND_INFLATED_CAP`] (set `max_inflated` for a client's link).
    pub fn new(max_frame: usize) -> Self {
        Self {
            threshold: None,
            enc: None,
            dec: None,
            buffer: Vec::new(),
            pos: 0,
            max_frame,
            max_inflated: CLIENTBOUND_INFLATED_CAP,
        }
    }

    /// The length of the next frame if it is wholly buffered: its wire
    /// length (prefix included) and its declared inflated size (the payload
    /// length when uncompressed).
    fn peek(&self) -> Result<Option<(usize, usize, usize)>, CodecError> {
        let avail = &self.buffer[self.pos..];
        let mut len: usize = 0;
        let mut prefix = 0;
        loop {
            let Some(&b) = avail.get(prefix) else {
                return Ok(None);
            };
            len |= usize::from(b & 0x7f) << (7 * prefix);
            prefix += 1;
            if b & 0x80 == 0 {
                break;
            }
            if prefix >= 3 {
                return Err(CodecError::FrameLength);
            }
        }
        if len > self.max_frame {
            return Err(CodecError::FrameLength);
        }
        if avail.len() < prefix + len {
            return Ok(None);
        }
        let payload = &avail[prefix..prefix + len];
        let inflated = match self.threshold {
            Some(_) => {
                use azalea::buf::AzBufVar;
                let declared = u32::azalea_read_var(&mut Cursor::new(payload))
                    .map_err(|e| CodecError::Compression(e.to_string()))?
                    as usize;
                if declared > self.max_inflated {
                    return Err(CodecError::Compression(format!(
                        "declared {declared} bytes inflated, over {}",
                        self.max_inflated
                    )));
                }
                // 0: sent uncompressed
                if declared == 0 { len } else { declared }
            }
            None => len,
        };
        Ok(Some((prefix, len, inflated)))
    }

    /// The next frame's inflated size, if it is wholly buffered (an error
    /// for a frame over the caps, before anything is inflated).
    pub fn next_inflated_len(&self) -> Result<Option<usize>, CodecError> {
        Ok(self.peek()?.map(|(_, _, n)| n))
    }

    /// Bytes received from the socket (encrypted if encryption is on).
    pub fn feed(&mut self, bytes: &[u8]) {
        let start = self.buffer.len();
        self.buffer.extend_from_slice(bytes);
        if let Some(dec) = &mut self.dec {
            azalea_crypto::decrypt_packet(dec, &mut self.buffer[start..]);
        }
    }

    /// Turn on AES-CFB8 both ways with the shared secret. Bytes already
    /// received past the current frame were sent encrypted (the client
    /// encrypts everything after its key response), so they are decrypted
    /// now.
    pub fn enable_encryption(&mut self, key: &[u8; 16]) {
        let (enc, mut dec) = azalea_crypto::create_cipher(key);
        azalea_crypto::decrypt_packet(&mut dec, &mut self.buffer[self.pos..]);
        self.enc = Some(enc);
        self.dec = Some(dec);
    }

    pub fn encrypted(&self) -> bool {
        self.enc.is_some()
    }

    /// Bytes buffered and not yet returned as frames.
    pub fn buffered(&self) -> usize {
        self.buffer.len() - self.pos
    }

    /// The next whole frame (packet id and body, decompressed), if one is
    /// buffered.
    pub fn next_frame(&mut self) -> Result<Option<Box<[u8]>>, CodecError> {
        let Some((prefix, len, _)) = self.peek()? else {
            return Ok(None);
        };
        let avail = &self.buffer[self.pos..];
        let payload = &avail[prefix..prefix + len];
        let frame = match self.threshold {
            Some(t) => compression_decoder(&mut Cursor::new(payload), t)
                .map_err(|e| CodecError::Compression(e.to_string()))?,
            None => payload.into(),
        };
        self.pos += prefix + len;
        if self.pos > 64 * 1024 && self.pos * 2 > self.buffer.len() {
            self.buffer.drain(..self.pos);
            self.pos = 0;
        }
        Ok(Some(frame))
    }

    /// Encode a frame (packet id and body) for the wire.
    pub fn encode(&mut self, raw: &[u8]) -> Vec<u8> {
        encode_to_network_packet(raw, self.threshold, &mut self.enc)
    }

    /// Encode a packet for the wire.
    pub fn encode_packet<P: ProtocolPacket + std::fmt::Debug>(&mut self, p: &P) -> Vec<u8> {
        // network-safe: serializing into a Vec has no IO to fail
        let raw = serialize_packet(p).unwrap_or_default();
        self.encode(&raw)
    }
}

/// Decode a frame as a packet of `P`, with the per-packet element budget,
/// without touching the bot's decode error counters. Bytes left over after
/// the packet are an error, as vanilla.
pub fn decode<P: ProtocolPacket>(raw: &[u8]) -> Result<P, String> {
    use azalea::buf::AzBufVar;
    let mut c = Cursor::new(raw);
    let _ = azalea::buf::limits::take_limit_hit();
    let res = azalea::buf::limits::with_element_budget(|| {
        let id = u32::azalea_read_var(&mut c).map_err(|e| e.to_string())?;
        P::read(id, &mut c).map_err(|e| e.to_string())
    });
    if let Some(limit) = azalea::buf::limits::take_limit_hit() {
        return Err(format!("limit {limit:?}"));
    }
    let p = res?;
    if (c.position() as usize) < raw.len() {
        return Err(format!(
            "{} bytes left over",
            raw.len() - c.position() as usize
        ));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use azalea_protocol::packets::login::{
        ServerboundHello, ServerboundLoginAcknowledged, ServerboundLoginPacket,
    };

    use super::*;

    fn hello() -> ServerboundLoginPacket {
        ServerboundLoginPacket::Hello(ServerboundHello {
            name: "player".into(),
            profile_id: uuid::Uuid::from_u128(7),
        })
    }

    #[test]
    fn frames_split_across_feeds_with_compression_and_cipher() {
        let key = [3u8; 16];
        let mut tx = FrameCodec::new(FRAME_CAP);
        let mut rx = FrameCodec::new(FRAME_CAP);
        tx.threshold = Some(8);
        rx.threshold = Some(8);
        tx.enable_encryption(&key);
        rx.enable_encryption(&key);
        let big: Vec<u8> = std::iter::once(0x05)
            .chain((0..2000).map(|i| i as u8))
            .collect();
        let mut wire = tx.encode_packet(&hello());
        wire.extend(tx.encode(&big));
        wire.extend(tx.encode_packet(&ServerboundLoginPacket::LoginAcknowledged(
            ServerboundLoginAcknowledged,
        )));
        // byte by byte
        let mut got = Vec::new();
        for b in wire {
            rx.feed(&[b]);
            while let Some(f) = rx.next_frame().unwrap() {
                got.push(f);
            }
        }
        assert_eq!(got.len(), 3);
        assert_eq!(decode::<ServerboundLoginPacket>(&got[0]).unwrap(), hello());
        assert_eq!(&*got[1], &big[..]);
        assert!(matches!(
            decode::<ServerboundLoginPacket>(&got[2]).unwrap(),
            ServerboundLoginPacket::LoginAcknowledged(_)
        ));
        assert_eq!(rx.buffered(), 0);
    }

    #[test]
    fn encryption_turned_on_mid_buffer_decrypts_what_follows() {
        // the key response, then (pipelined, encrypted) the next frame, in
        // one read
        let key = [9u8; 16];
        let mut client = FrameCodec::new(FRAME_CAP);
        let mut wire = client.encode_packet(&hello());
        client.enable_encryption(&key);
        wire.extend(client.encode_packet(&hello()));
        let mut server = FrameCodec::new(FRAME_CAP);
        server.feed(&wire);
        assert!(server.next_frame().unwrap().is_some());
        server.enable_encryption(&key);
        let f = server.next_frame().unwrap().unwrap();
        assert_eq!(decode::<ServerboundLoginPacket>(&f).unwrap(), hello());
    }

    #[test]
    fn oversized_and_wide_prefixes_are_errors() {
        let mut c = FrameCodec::new(PRE_AUTH_FRAME_CAP);
        // 4097 as a varint
        c.feed(&[0x81, 0x20]);
        assert_eq!(c.next_frame(), Err(CodecError::FrameLength));
        let mut c = FrameCodec::new(FRAME_CAP);
        c.feed(&[0xff, 0xff, 0xff, 0x01]);
        assert_eq!(c.next_frame(), Err(CodecError::FrameLength));
        // incomplete is not an error
        let mut c = FrameCodec::new(FRAME_CAP);
        c.feed(&[0x05, 0x00]);
        assert_eq!(c.next_frame(), Ok(None));
    }

    /// The pre-auth codec inflates at most its frame cap (the login
    /// acknowledgement comes after compression is on).
    #[test]
    fn pre_auth_inflation_is_capped_too() {
        let mut tx = FrameCodec::new(FRAME_CAP);
        tx.threshold = Some(256);
        let mut rx = FrameCodec {
            threshold: Some(256),
            ..FrameCodec::default()
        };
        rx.feed(&tx.encode(&vec![0u8; PRE_AUTH_FRAME_CAP + 1]));
        assert!(matches!(rx.next_frame(), Err(CodecError::Compression(_))));
        let mut rx = FrameCodec {
            threshold: Some(256),
            ..FrameCodec::default()
        };
        rx.feed(&tx.encode(&vec![0u8; PRE_AUTH_FRAME_CAP]));
        assert_eq!(rx.next_frame().unwrap().unwrap().len(), PRE_AUTH_FRAME_CAP);
    }

    #[test]
    fn decode_refuses_leftovers_and_unknown_ids() {
        let mut raw = serialize_packet(&hello()).unwrap().into_vec();
        assert!(decode::<ServerboundLoginPacket>(&raw).is_ok());
        raw.push(0);
        assert!(decode::<ServerboundLoginPacket>(&raw).is_err());
        assert!(decode::<ServerboundLoginPacket>(&[0x7f]).is_err());
    }
}

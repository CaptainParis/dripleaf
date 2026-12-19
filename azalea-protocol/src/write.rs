//! Write packets to a stream.

use std::{cell::RefCell, fmt::Debug, io};

use azalea_buf::AzBufVar;
use azalea_crypto::Aes128CfbEnc;
use flate2::{Compress, Compression, FlushCompress, Status};
use thiserror::Error;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tracing::trace;

use crate::{
    packets::ProtocolPacket,
    read::{MAX_FRAME_LENGTH, MAXIMUM_UNCOMPRESSED_LENGTH},
};

pub async fn write_packet<P, W>(
    packet: &P,
    stream: &mut W,
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbEnc>,
) -> io::Result<()>
where
    P: ProtocolPacket + Debug,
    W: AsyncWrite + Unpin + Send,
{
    trace!("Sending packet: {packet:?}");
    let raw_packet = serialize_packet(packet).map_err(io::Error::other)?;
    write_raw_packet(&raw_packet, stream, compression_threshold, cipher).await
}

/// The capacity a thread's scratch buffer keeps between packets. One large
/// packet (they go up to 8 MiB) would otherwise pin its size for as long as
/// the thread lives, in every thread that writes packets.
const KEPT_SCRATCH_CAPACITY: usize = 64 << 10;

/// Give back a scratch buffer that one packet made large.
fn release_if_large(buf: &mut Vec<u8>) {
    if buf.capacity() > KEPT_SCRATCH_CAPACITY {
        // the allocation is what is given back: `clear` would keep it
        #[allow(clippy::new_instead_of_clear)]
        {
            *buf = Vec::new();
        }
    }
}

thread_local! {
    /// Where a packet is serialized before its size is known. It is reused,
    /// so a packet costs the one allocation of its exact size and not the
    /// steps of a growing buffer.
    static SERIALIZED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

pub fn serialize_packet<P: ProtocolPacket + Debug>(
    packet: &P,
) -> Result<Box<[u8]>, PacketEncodeError> {
    SERIALIZED.with(|scratch| {
        // A packet's writer doesn't serialize packets, but if one ever did,
        // it would find the scratch buffer taken: it gets a buffer of its
        // own then.
        let mut own = Vec::new();
        let mut scratch = scratch.try_borrow_mut();
        let buf = match &mut scratch {
            Ok(scratch) => &mut **scratch,
            Err(_) => &mut own,
        };
        buf.clear();
        let serialized = serialize_packet_into(packet, buf).map(|()| Box::from(&**buf));
        release_if_large(buf);
        serialized
    })
}

/// Write the id and the body of `packet` to the end of `buf`.
fn serialize_packet_into<P: ProtocolPacket + Debug>(
    packet: &P,
    buf: &mut Vec<u8>,
) -> Result<(), PacketEncodeError> {
    packet.id().azalea_write_var(buf)?;
    packet.write(buf)?;
    if buf.len() > MAXIMUM_UNCOMPRESSED_LENGTH as usize {
        return Err(PacketEncodeError::TooBig {
            actual: buf.len(),
            maximum: MAXIMUM_UNCOMPRESSED_LENGTH as usize,
            packet_string: format!("{packet:?}"),
        });
    }
    Ok(())
}

pub async fn write_raw_packet<W>(
    raw_packet: &[u8],
    stream: &mut W,
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbEnc>,
) -> io::Result<()>
where
    W: AsyncWrite + Unpin + Send,
{
    let network_packet = encode_to_network_packet(raw_packet, compression_threshold, cipher)?;
    stream.write_all(&network_packet).await
}

pub async fn write_raw_packets<W>(
    raw_packets: impl Iterator<Item = &[u8]>,
    stream: &mut W,
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbEnc>,
) -> io::Result<()>
where
    W: AsyncWrite + Unpin + Send,
{
    let mut buffer = Vec::new();
    let mut result = Ok(());
    for raw_packet in raw_packets {
        result = encode_into(&mut buffer, raw_packet, compression_threshold, cipher);
        if result.is_err() {
            break;
        }
    }
    // The packets before a failed one are still written: they already went
    // through the cipher, so dropping them would desync the stream.
    stream.write_all(&buffer).await?;
    result.map_err(io::Error::from)
}

struct CompressState {
    compress: Option<Compress>,
    out: Vec<u8>,
}

thread_local! {
    static COMPRESSOR: RefCell<CompressState> =
        const { RefCell::new(CompressState { compress: None, out: Vec::new() }) };
}

fn with_compressed<R>(data: &[u8], f: impl FnOnce(&[u8]) -> R) -> R {
    COMPRESSOR.with(|slot| {
        let mut slot = slot.borrow_mut();
        let mut state = slot
            .compress
            .take()
            .unwrap_or_else(|| Compress::new(Compression::default(), true));
        state.reset();
        slot.out.clear();
        loop {
            let consumed = state.total_in() as usize;
            slot.out.reserve(data.len() - consumed + 64);
            // network-safe: consumed is at most data.len(), the compressor
            // can only consume input it was given; compressing a slice into
            // a Vec has no IO to fail
            let status = state
                .compress_vec(&data[consumed..], &mut slot.out, FlushCompress::Finish)
                .unwrap();
            if status == Status::StreamEnd {
                break;
            }
        }
        slot.compress = Some(state);
        let result = f(&slot.out);
        release_if_large(&mut slot.out);
        result
    })
}

fn varint_len(mut value: u32) -> usize {
    let mut len = 1;
    while value >= 0x80 {
        value >>= 7;
        len += 1;
    }
    len
}

/// Frame a serialized packet for the network: compress it if it's at least
/// `compression_threshold` bytes, prefix it with its length, and encrypt it.
///
/// Fails with [`FrameTooLargeError`] if the frame would be longer than
/// [`MAX_FRAME_LENGTH`]; the cipher isn't advanced then.
pub fn encode_to_network_packet(
    raw_packet: &[u8],
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbEnc>,
) -> Result<Vec<u8>, FrameTooLargeError> {
    let mut out = Vec::new();
    encode_into(&mut out, raw_packet, compression_threshold, cipher)?;
    Ok(out)
}

/// A frame that the other side would refuse: its length doesn't fit in the 3
/// byte VarInt prefix vanilla reads (`Varint21FrameDecoder`) and writes
/// (`Varint21LengthFieldPrepender`).
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[error("Frame too large (is {actual} bytes, should be at most {maximum})")]
pub struct FrameTooLargeError {
    pub actual: usize,
    pub maximum: usize,
}

impl From<FrameTooLargeError> for io::Error {
    fn from(e: FrameTooLargeError) -> Self {
        io::Error::new(io::ErrorKind::InvalidInput, e)
    }
}

fn check_frame_length(length: usize) -> Result<u32, FrameTooLargeError> {
    if length > MAX_FRAME_LENGTH {
        return Err(FrameTooLargeError {
            actual: length,
            maximum: MAX_FRAME_LENGTH,
        });
    }
    Ok(length as u32)
}

/// Append the frame of `raw_packet` to `out` (see
/// [`encode_to_network_packet`]). On an error, `out` and the cipher are left
/// as they were.
pub fn encode_into(
    out: &mut Vec<u8>,
    raw_packet: &[u8],
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbEnc>,
) -> Result<(), FrameTooLargeError> {
    trace!("Writing raw packet: {raw_packet:?}");
    let start = out.len();
    // An empty packet is never compressed: its data length of 0 is how the
    // format marks an uncompressed frame, so the reader would take the
    // deflate stream for the packet itself.
    if let Some(threshold) = compression_threshold
        && raw_packet.len() >= threshold as usize
        && !raw_packet.is_empty()
    {
        with_compressed(raw_packet, |compressed| {
            let frame_length =
                check_frame_length(varint_len(raw_packet.len() as u32) + compressed.len())?;
            // network-safe: writing into a Vec can't fail
            let _ = frame_length.azalea_write_var(out);
            let _ = (raw_packet.len() as u32).azalea_write_var(out);
            out.extend_from_slice(compressed);
            Ok(())
        })?;
    } else {
        let frame_length = check_frame_length(match compression_threshold {
            Some(_) => 1 + raw_packet.len(),
            None => raw_packet.len(),
        })?;
        // network-safe: writing into a Vec can't fail
        let _ = frame_length.azalea_write_var(out);
        if compression_threshold.is_some() {
            let _ = 0_u32.azalea_write_var(out);
        }
        out.extend_from_slice(raw_packet);
    }
    // if we were given a cipher, encrypt the packet
    if let Some(cipher) = cipher {
        // network-safe: start was out.len() before this packet was appended
        // and out only grew since
        azalea_crypto::encrypt_packet(cipher, &mut out[start..]);
    }
    Ok(())
}

pub fn compression_encoder(
    data: &[u8],
    compression_threshold: u32,
) -> Result<Vec<u8>, PacketCompressError> {
    let n = data.len();
    // if it's less than the compression threshold, don't compress
    if n < compression_threshold as usize {
        let mut buf = Vec::with_capacity(1 + n);
        0_u32.azalea_write_var(&mut buf)?;
        io::Write::write_all(&mut buf, data)?;
        Ok(buf)
    } else {
        // otherwise, compress
        let mut buf = Vec::new();
        // prepend the length
        (n as u32).azalea_write_var(&mut buf)?;
        // write deflated data to buf
        with_compressed(data, |compressed| buf.extend_from_slice(compressed));
        Ok(buf)
    }
}

#[derive(Debug, Error)]
pub enum PacketEncodeError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("Packet too big (is {actual} bytes, should be less than {maximum}): {packet_string}")]
    TooBig {
        actual: usize,
        maximum: usize,
        packet_string: String,
    },
}

#[derive(Debug, Error)]
pub enum PacketCompressError {
    #[error("{0}")]
    Io(#[from] io::Error),
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read as _};

    use super::{
        compression_encoder, encode_into, encode_to_network_packet, write_raw_packet,
        write_raw_packets,
    };
    use crate::read::{MAX_FRAME_LENGTH, compression_decoder, read_raw_packet_from_buffer};

    fn reference_compressed(data: &[u8]) -> Vec<u8> {
        let mut compressed = Vec::new();
        flate2::bufread::ZlibEncoder::new(data, flate2::Compression::default())
            .read_to_end(&mut compressed)
            .unwrap();
        let mut out = Vec::new();
        azalea_buf::AzBufVar::azalea_write_var(&(data.len() as u32), &mut out).unwrap();
        out.extend_from_slice(&compressed);
        out
    }

    /// Bytes that deflate can't shrink.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    /// A large packet doesn't leave its size behind in the thread's
    /// compressor, and the packets after it still compress as before.
    #[test]
    fn the_compressor_gives_back_the_buffer_of_a_large_packet() {
        let kept = || super::COMPRESSOR.with(|c| c.borrow().out.capacity());
        let small = vec![7u8; 300];
        assert_eq!(
            compression_encoder(&small, 256).unwrap(),
            reference_compressed(&small)
        );
        assert!(kept() <= super::KEPT_SCRATCH_CAPACITY, "{}", kept());
        let after_small = kept();
        assert!(
            after_small > 0,
            "a small packet's buffer is kept for the next"
        );

        let large = noise(1 << 20);
        let compressed = compression_encoder(&large, 256).unwrap();
        assert!(compressed.len() > 1 << 20, "it doesn't shrink");
        assert_eq!(compressed, reference_compressed(&large));
        assert_eq!(kept(), 0, "given back");

        assert_eq!(
            compression_encoder(&small, 256).unwrap(),
            reference_compressed(&small)
        );
        let decoded = compression_decoder(&mut Cursor::new(&compressed), 256).unwrap();
        assert_eq!(&decoded[..], &large[..]);
    }

    /// A packet is serialized through the thread's scratch buffer to the
    /// same bytes as into a buffer of its own. The buffer of a large packet
    /// is given back, and a serializer that finds the buffer taken still
    /// works.
    #[test]
    fn packets_serialize_through_a_reused_buffer() {
        use crate::packets::{
            Packet, ProtocolPacket,
            game::{ClientboundCustomPayload, ClientboundGamePacket, ClientboundKeepAlive},
        };

        let direct = |packet: &ClientboundGamePacket| {
            let mut buf = Vec::new();
            azalea_buf::AzBufVar::azalea_write_var(&packet.id(), &mut buf).unwrap();
            packet.write(&mut buf).unwrap();
            buf.into_boxed_slice()
        };
        let kept = || super::SERIALIZED.with(|s| s.borrow().capacity());
        let small: ClientboundGamePacket = ClientboundKeepAlive { id: 0x0123_4567 }.into_variant();
        let large: ClientboundGamePacket = ClientboundCustomPayload {
            identifier: "test:noise".into(),
            data: noise(200 << 10).into(),
        }
        .into_variant();

        assert_eq!(super::serialize_packet(&small).unwrap(), direct(&small));
        let after_small = kept();
        assert!(after_small > 0 && after_small <= super::KEPT_SCRATCH_CAPACITY);
        assert_eq!(super::serialize_packet(&small).unwrap(), direct(&small));
        assert_eq!(kept(), after_small, "reused, not grown");

        assert_eq!(super::serialize_packet(&large).unwrap(), direct(&large));
        assert_eq!(kept(), 0, "given back");

        // the scratch buffer is taken, as it would be for a nested call
        super::SERIALIZED.with(|scratch| {
            let _taken = scratch.borrow_mut();
            assert_eq!(super::serialize_packet(&small).unwrap(), direct(&small));
        });
        assert_eq!(super::serialize_packet(&small).unwrap(), direct(&small));
    }

    #[test]
    fn reused_compressor_matches_fresh_encoder() {
        let payloads: Vec<Vec<u8>> = vec![
            vec![0; 300],
            (0..5000u32).map(|i| (i % 251) as u8).collect(),
            vec![7; 256],
        ];
        for data in &payloads {
            for _ in 0..2 {
                assert_eq!(
                    compression_encoder(data, 256).unwrap(),
                    reference_compressed(data)
                );
            }
            let framed = encode_to_network_packet(data, Some(256), &mut None).unwrap();
            let mut buffer = Cursor::new(framed);
            let raw = read_raw_packet_from_buffer::<tokio::io::Empty>(&mut buffer, Some(256))
                .unwrap()
                .unwrap();
            assert_eq!(&*raw, &data[..]);
            let encoded = compression_encoder(data, 256).unwrap();
            let decoded = compression_decoder(&mut Cursor::new(&encoded[..]), 256).unwrap();
            assert_eq!(&*decoded, &data[..]);
        }
    }

    /// A pseudo-random payload (xorshift), so deflate can't shrink it.
    fn incompressible(len: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    /// A frame longer than vanilla's 3 byte length prefix allows is an
    /// error. It used to be written with a 4 byte prefix, which the server
    /// rejects (and which desyncs the stream).
    #[test]
    fn frames_longer_than_the_length_prefix_allows_are_rejected() {
        use azalea_crypto::create_cipher;

        // without compression: the frame is the packet
        let largest = vec![1; MAX_FRAME_LENGTH];
        let framed = encode_to_network_packet(&largest, None, &mut None).unwrap();
        assert_eq!(framed.len(), 3 + MAX_FRAME_LENGTH);
        assert_eq!(&framed[..3], &[0xff, 0xff, 0x7f]);

        let too_large = vec![1; MAX_FRAME_LENGTH + 1];
        let error = encode_to_network_packet(&too_large, None, &mut None).unwrap_err();
        assert_eq!(error.actual, MAX_FRAME_LENGTH + 1);
        assert_eq!(error.maximum, MAX_FRAME_LENGTH);

        // below the threshold: one more byte for the data length of 0
        assert!(encode_to_network_packet(&largest, Some(u32::MAX), &mut None).is_err());

        // compressed: it's the compressed size that counts
        assert!(encode_to_network_packet(&too_large, Some(256), &mut None).is_ok());
        let random = incompressible(MAX_FRAME_LENGTH + 1);
        assert!(encode_to_network_packet(&random, Some(256), &mut None).is_err());

        // a rejected packet leaves the buffer and the cipher untouched, so
        // the next packet is encrypted as if it was never there
        let key = [7; 16];
        let mut cipher = Some(create_cipher(&key).0);
        let mut out = vec![9, 9];
        assert!(encode_into(&mut out, &too_large, None, &mut cipher).is_err());
        assert_eq!(out, [9, 9]);
        encode_into(&mut out, &[1, 2, 3], None, &mut cipher).unwrap();
        let expected =
            encode_to_network_packet(&[1, 2, 3], None, &mut Some(create_cipher(&key).0)).unwrap();
        assert_eq!(&out[2..], &expected[..]);
    }

    #[tokio::test]
    async fn a_batch_writes_the_packets_before_an_oversized_one() {
        let too_large = vec![1; MAX_FRAME_LENGTH + 1];
        let packets: [&[u8]; 3] = [&[1, 2], &too_large, &[3]];
        let mut stream = Vec::new();
        let error = write_raw_packets(packets.into_iter(), &mut stream, None, &mut None)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(stream, [2, 1, 2]);

        let error = write_raw_packet(&too_large, &mut stream, None, &mut None)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(stream, [2, 1, 2]);
    }

    /// With a threshold of 0 an empty packet used to be compressed and
    /// written with a data length of 0, which means "not compressed".
    #[test]
    fn an_empty_packet_is_never_compressed() {
        for threshold in [0, 1, 256] {
            let framed = encode_to_network_packet(&[], Some(threshold), &mut None).unwrap();
            assert_eq!(framed, [1, 0], "threshold {threshold}");
            let mut buffer = Cursor::new(framed);
            let raw = read_raw_packet_from_buffer::<tokio::io::Empty>(&mut buffer, Some(threshold))
                .unwrap()
                .unwrap();
            assert!(raw.is_empty());
        }
        assert_eq!(encode_to_network_packet(&[], None, &mut None).unwrap(), [0]);

        // a one byte packet is still compressed at threshold 0
        let framed = encode_to_network_packet(&[5], Some(0), &mut None).unwrap();
        let mut buffer = Cursor::new(framed);
        let raw = read_raw_packet_from_buffer::<tokio::io::Empty>(&mut buffer, Some(0))
            .unwrap()
            .unwrap();
        assert_eq!(&*raw, &[5]);
    }
}

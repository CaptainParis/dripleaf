//! Read packets from a stream.
#![allow(clippy::redundant_field_names, reason = "Triggered by `Error` derive")]

use std::{
    backtrace::Backtrace, cell::RefCell, env, fmt::Debug, io, io::Cursor, ops::Range,
    sync::LazyLock,
};

use azalea_buf::{AzBufVar, BufReadError};
use azalea_core::decode_errors::{DecodeErrorKind, record_decode_error};
use azalea_crypto::Aes128CfbDec;
use flate2::{Decompress, FlushDecompress, Status};
use futures_lite::future;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_util::bytes::Buf;
use tracing::trace;

use crate::packets::ProtocolPacket;

#[derive(Debug, Error)]
pub enum ReadPacketError {
    #[error("Error reading packet {packet_name} (id {packet_id}): {source}")]
    Parse {
        packet_id: u32,
        packet_name: String,
        backtrace: Box<Backtrace>,
        source: BufReadError,
    },
    #[error("Unknown packet id {id} in state {state_name}")]
    UnknownPacketId { state_name: String, id: u32 },
    #[error("Couldn't read packet id")]
    ReadPacketId { source: BufReadError },
    #[error(transparent)]
    Decompress {
        #[from]
        #[backtrace]
        source: DecompressionError,
    },
    #[error(transparent)]
    FrameSplitter {
        #[from]
        #[backtrace]
        source: FrameSplitterError,
    },
    #[error("Leftover data after reading packet {packet_name}: {data:?}")]
    LeftoverData { data: Vec<u8>, packet_name: String },
    #[error(transparent)]
    IoError {
        #[from]
        #[backtrace]
        source: io::Error,
    },
    #[error("Connection closed")]
    ConnectionClosed,
}

#[derive(Debug, Error)]
pub enum FrameSplitterError {
    #[error("Couldn't read VarInt length for packet. The previous packet may have been corrupted")]
    LengthRead {
        #[from]
        source: BufReadError,
    },
    #[error("Io error")]
    Io {
        #[from]
        #[backtrace]
        source: io::Error,
    },
    /// The frame length prefix is wider than 3 bytes, so the frame would be
    /// longer than `max` (vanilla: "length wider than 21-bit").
    #[error("Frame length prefix wider than 21 bits (max {max} bytes, read {size} so far)")]
    BadLength { max: usize, size: usize },
    #[error("Connection reset by peer")]
    ConnectionReset,
    #[error("Connection closed")]
    ConnectionClosed,
}

/// The longest frame vanilla can receive. Its length prefix is at most 3
/// VarInt bytes (`Varint21FrameDecoder`).
pub const MAX_FRAME_LENGTH: usize = (1 << 21) - 1;

/// Read a frame length prefix from the start of `data`, as
/// `Varint21FrameDecoder.copyVarint` does.
///
/// Returns the length and the size of the prefix, or `Ok(None)` if more bytes
/// are needed. A prefix wider than 3 bytes is an error at once.
fn read_frame_length(data: &[u8]) -> Result<Option<(usize, usize)>, FrameSplitterError> {
    let mut length = 0usize;
    for (i, &byte) in data.iter().take(3).enumerate() {
        length |= ((byte & 0x7f) as usize) << (7 * i);
        if byte & 0x80 == 0 {
            return Ok(Some((length, i + 1)));
        }
    }
    if data.len() >= 3 {
        return Err(FrameSplitterError::BadLength {
            max: MAX_FRAME_LENGTH,
            size: length,
        });
    }
    Ok(None)
}

/// Read a length, then read that amount of bytes from the buffer. If
/// there's not enough data yet, `None` is returned.
///
/// A length prefix wider than 3 bytes is an error before anything more is
/// buffered, so a frame is never longer than [`MAX_FRAME_LENGTH`].
///
/// On success returns the range of the frame's bytes in the buffer (after
/// the length prefix). The caller reads them from the buffer before the
/// next call; consumed bytes are dropped then, or by
/// [`reset_if_consumed`] once the range was read out.
fn parse_frame(buffer: &mut Cursor<Vec<u8>>) -> Result<Option<Range<usize>>, FrameSplitterError> {
    let start = (buffer.position() as usize).min(buffer.get_ref().len());
    // network-safe: start is at most the length (min above)
    let available = &buffer.get_ref()[start..];
    let Some((length, prefix_length)) = read_frame_length(available)? else {
        compact(buffer, start);
        return Ok(None);
    };
    if available
        .get(prefix_length..prefix_length + length)
        .is_none()
    {
        // the rest of the frame hasn't arrived yet
        compact(buffer, start);
        return Ok(None);
    }
    let frame_start = start + prefix_length;
    let frame_end = frame_start + length;
    buffer.advance(prefix_length + length);
    Ok(Some(frame_start..frame_end))
}

/// Drop the consumed frame once its bytes were read out of the buffer.
fn reset_if_consumed(buffer: &mut Cursor<Vec<u8>>) {
    if buffer.position() == buffer.get_ref().len() as u64 {
        // reset the inner vec once we've reached the end of the buffer so we
        // don't keep leaking memory
        buffer.get_mut().clear();

        // cap idle capacity at 16 KiB to bound per-connection memory in swarms
        buffer.get_mut().shrink_to(16 * 1024);

        buffer.set_position(0);
    }
}

/// Drops the frames already split from the front of the buffer before more
/// bytes are appended. Without it the buffer was only emptied when a read
/// happened to end on a frame boundary, so while reads ended mid-frame
/// (fragmented TCP, or a server holding back each frame's last byte) it kept
/// every byte of the session. Moves only the partial frame, once.
fn compact(buffer: &mut Cursor<Vec<u8>>, start: usize) {
    if start > 0 {
        let v = buffer.get_mut();
        v.drain(..start);
        // Also give back the capacity a big frame left behind, as when the
        // buffer empties. Reads that keep ending mid-frame never empty it.
        if v.capacity() > (16 << 10).max(4 * v.len()) {
            v.shrink_to((16 << 10).max(v.len()));
        }
        buffer.set_position(0);
    }
}

fn frame_splitter(
    buffer: &mut Cursor<Vec<u8>>,
) -> Result<Option<Range<usize>>, FrameSplitterError> {
    // https://tokio.rs/tokio/tutorial/framing
    parse_frame(buffer)
}

/// Read the body of one packet with `read`, the way every state's
/// [`ProtocolPacket::read`] does for each of its packets.
///
/// A decode error becomes a [`ReadPacketError::Parse`] that names the
/// packet. In debug builds, bytes left over after the packet are a
/// [`ReadPacketError::LeftoverData`].
///
/// This is one function called from every match arm of the generated
/// `read`, and not code expanded into each arm: expanded, each packet's
/// temporaries got their own stack slots in unoptimized builds, and the
/// frame of `read` grew with the number of packets in the state.
#[doc(hidden)]
pub fn read_packet_body<S>(
    buf: &mut Cursor<&[u8]>,
    packet_id: u32,
    packet_name: &'static str,
    read: fn(&mut Cursor<&[u8]>) -> Result<S, BufReadError>,
) -> Result<S, Box<ReadPacketError>> {
    let data = read(buf).map_err(|source| ReadPacketError::Parse {
        source,
        packet_id,
        backtrace: Box::new(Backtrace::capture()),
        packet_name: packet_name.to_owned(),
    })?;
    #[cfg(debug_assertions)]
    {
        let mut leftover = Vec::new();
        let _ = io::Read::read_to_end(buf, &mut leftover);
        if !leftover.is_empty() {
            return Err(Box::new(ReadPacketError::LeftoverData {
                packet_name: packet_name.to_owned(),
                data: leftover,
            }));
        }
    }
    Ok(data)
}

pub fn deserialize_packet<P: ProtocolPacket + Debug>(
    stream: &mut Cursor<&[u8]>,
) -> Result<P, Box<ReadPacketError>> {
    azalea_buf::limits::take_limit_hit();
    let res = azalea_buf::limits::with_element_budget(|| {
        // Packet ID
        u32::azalea_read_var(stream)
            .map_err(|e| Box::new(ReadPacketError::ReadPacketId { source: e }))
            .and_then(|packet_id| P::read(packet_id, stream))
    });
    // a limit that tripped is counted as its own kind, even if a reader on
    // the way up replaced the error (or, if it recovered, the packet still
    // lost data)
    let limit = azalea_buf::limits::take_limit_hit();
    if let Err(err) = &res {
        // decode error hooks: unknown packet id, and packet id/body parse
        // failures
        record_decode_error(match (limit, &**err) {
            (Some(limit), _) => limit.into(),
            (None, ReadPacketError::UnknownPacketId { .. }) => DecodeErrorKind::UnknownPacketId,
            (None, _) => DecodeErrorKind::PacketBody,
        });
    } else if let Some(limit) = limit {
        record_decode_error(limit.into());
    }
    res
}

// this is always true in multiplayer, false in singleplayer
static VALIDATE_DECOMPRESSED: bool = true;

pub static MAXIMUM_UNCOMPRESSED_LENGTH: u32 = 8_388_608;

#[derive(Debug, Error)]
pub enum DecompressionError {
    #[error("Couldn't read VarInt length for data")]
    LengthReadError {
        #[from]
        source: BufReadError,
    },
    #[error("Io error")]
    Io {
        #[from]
        #[backtrace]
        source: io::Error,
    },
    #[error("Badly compressed packet - size of {size} is below server threshold of {threshold}")]
    BelowCompressionThreshold { size: u32, threshold: u32 },
    #[error(
        "Badly compressed packet - size of {size} is larger than protocol maximum of {maximum}"
    )]
    AboveCompressionThreshold { size: u32, maximum: u32 },
    #[error(
        "Badly compressed packet - actual length of uncompressed payload {actual} does not match declared size {declared}"
    )]
    SizeMismatch { actual: usize, declared: u32 },
}

impl DecompressionError {
    /// The decode error counter kind for this error.
    pub fn kind(&self) -> DecodeErrorKind {
        match self {
            DecompressionError::AboveCompressionThreshold { .. }
            | DecompressionError::SizeMismatch { .. } => DecodeErrorKind::DecompressedSize,
            _ => DecodeErrorKind::Frame,
        }
    }
}

/// Get the decompressed bytes from a packet.
///
/// The stream must have already been decrypted before passing it to this
/// function.
///
/// As vanilla's `CompressionDecoder`: the declared size must be at least the
/// threshold and at most [`MAXIMUM_UNCOMPRESSED_LENGTH`], and the inflated
/// data must be exactly the declared size. Inflating stops one byte past the
/// declared size, so a zip bomb never produces more than that.
pub fn compression_decoder(
    stream: &mut Cursor<&[u8]>,
    compression_threshold: u32,
) -> Result<Box<[u8]>, DecompressionError> {
    // Data Length
    let n = u32::azalea_read_var(stream)?;
    if n == 0 {
        // no data size, no compression
        let start = (stream.position() as usize).min(stream.get_ref().len());
        // network-safe: start is at most the length (min above)
        let buf = stream.get_ref()[start..].to_vec().into_boxed_slice();
        stream.set_position(stream.get_ref().len() as u64);
        return Ok(buf);
    }

    if VALIDATE_DECOMPRESSED {
        if n < compression_threshold {
            return Err(DecompressionError::BelowCompressionThreshold {
                size: n,
                threshold: compression_threshold,
            });
        }
        if n > MAXIMUM_UNCOMPRESSED_LENGTH {
            return Err(DecompressionError::AboveCompressionThreshold {
                size: n,
                maximum: MAXIMUM_UNCOMPRESSED_LENGTH,
            });
        }
    }

    let start = (stream.position() as usize).min(stream.get_ref().len());
    // network-safe: start is at most the length (min above)
    let input = &stream.get_ref()[start..];
    let (decoded_buf, consumed) = INFLATE.with_borrow_mut(|state| {
        let state = state.get_or_insert_with(|| Decompress::new(true));
        state.reset(true);
        inflate_at_most(state, input, n as usize + 1)
    })?;
    stream.set_position((start + consumed) as u64);
    if decoded_buf.len() != n as usize {
        return Err(DecompressionError::SizeMismatch {
            actual: decoded_buf.len(),
            declared: n,
        });
    }

    Ok(decoded_buf.into_boxed_slice())
}

thread_local! {
    /// One inflate state per thread, reset for each frame. Building a
    /// `ZlibDecoder` per frame allocated the zlib state and a 32 KiB read
    /// buffer for every compressed frame on the thread reading the
    /// connection.
    static INFLATE: RefCell<Option<Decompress>> = const { RefCell::new(None) };
}

/// Inflates `input` (a zlib stream) until the stream ends or `limit` bytes
/// came out, whichever is first. Returns the output and the number of input
/// bytes consumed.
///
/// The errors match reading a `ZlibDecoder` through `take(limit)` to the end:
/// - input that runs out before the end of the stream (and before `limit`) is
///   an `UnexpectedEof` error;
/// - a corrupt stream, including a bad checksum, is an `InvalidInput` error.
fn inflate_at_most(
    state: &mut Decompress,
    input: &[u8],
    limit: usize,
) -> Result<(Vec<u8>, usize), DecompressionError> {
    let io_error = |kind, e: &str| DecompressionError::Io {
        source: io::Error::new(kind, e),
    };
    // preallocate at most 1 MiB (limit is the declared size plus one); a
    // larger packet grows the buffer as it's actually inflated
    let declared = limit - 1;
    let mut out = Vec::with_capacity(declared.min(1 << 20));
    let mut ended = false;
    while out.len() < limit {
        let (in_before, out_before) = (state.total_in(), state.total_out());
        // network-safe: consumed is at most the length (min)
        let rest = &input[(in_before as usize).min(input.len())..];
        let status = if out.len() < out.capacity() {
            // writes at most the spare capacity, which never reaches past
            // limit (the reserve below)
            state.decompress_vec(rest, &mut out, FlushDecompress::None)
        } else if out.len() == declared {
            // full at exactly the declared size: probe one byte past it, so a
            // matching frame needs no bigger buffer and a longer one is still
            // seen (as `read_to_end` does)
            let mut probe = [0u8; 1];
            let status = state.decompress(rest, &mut probe, FlushDecompress::None);
            if state.total_out() > out_before {
                // network-safe: index 0 of a one-byte array
                out.push(probe[0]);
            }
            status
        } else {
            let room = (declared - out.len()).min(out.len().max(1 << 15));
            out.reserve_exact(room);
            continue;
        }
        .map_err(|_| io_error(io::ErrorKind::InvalidInput, "corrupt deflate stream"))?;
        if status == Status::StreamEnd {
            ended = true;
            break;
        }
        if state.total_in() == in_before && state.total_out() == out_before {
            // the input ran out
            break;
        }
    }
    if !ended && out.len() < limit {
        return Err(io_error(
            io::ErrorKind::UnexpectedEof,
            "incomplete deflate stream",
        ));
    }
    let consumed = (state.total_in() as usize).min(input.len());
    Ok((out, consumed))
}

/// Read a single packet from a stream.
///
/// The buffer is required because servers may send multiple packets in the
/// same frame, so we need to store the packet data that's left to read.
///
/// The current protocol state must be passed as a generic.
///
/// For the non-waiting version, see [`try_read_packet`].
pub async fn read_packet<P: ProtocolPacket + Debug, R>(
    stream: &mut R,
    buffer: &mut Cursor<Vec<u8>>,
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbDec>,
) -> Result<P, Box<ReadPacketError>>
where
    R: AsyncRead + Unpin + Send + Sync,
{
    let raw_packet = read_raw_packet(stream, buffer, compression_threshold, cipher).await?;
    let packet = deserialize_packet(&mut Cursor::new(&raw_packet))?;
    Ok(packet)
}

/// Try to read a single packet from a stream. Returns None if we haven't
/// received a full packet yet.
pub fn try_read_packet<P: ProtocolPacket + Debug, R>(
    stream: &mut R,
    buffer: &mut Cursor<Vec<u8>>,
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbDec>,
) -> Result<Option<P>, Box<ReadPacketError>>
where
    R: AsyncRead + Unpin + Send + Sync,
{
    let Some(raw_packet) = try_read_raw_packet(stream, buffer, compression_threshold, cipher)?
    else {
        return Ok(None);
    };
    let packet = deserialize_packet(&mut Cursor::new(&raw_packet))?;
    Ok(Some(packet))
}

pub async fn read_raw_packet<R>(
    stream: &mut R,
    buffer: &mut Cursor<Vec<u8>>,
    compression_threshold: Option<u32>,
    // this has to be a &mut Option<T> instead of an Option<&mut T> because
    // otherwise the borrow checker complains about the cipher being moved
    cipher: &mut Option<Aes128CfbDec>,
) -> Result<Box<[u8]>, Box<ReadPacketError>>
where
    R: AsyncRead + Unpin + Send + Sync,
{
    loop {
        if let Some(buf) = read_raw_packet_from_buffer::<R>(buffer, compression_threshold)? {
            // we got a full packet!!
            return Ok(buf);
        };

        buffer.get_mut().reserve(4096);
        let old_len = buffer.get_ref().len();
        let read = stream
            .read_buf(buffer.get_mut())
            .await
            .map_err(ReadPacketError::from)?;
        if read == 0 {
            return Err(Box::new(ReadPacketError::ConnectionClosed));
        }
        if let Some(cipher) = cipher {
            // network-safe: old_len was the buffer length before the read
            // appended to it
            let new_data = &mut buffer.get_mut()[old_len..];
            azalea_crypto::decrypt_packet(cipher, new_data);
        }
    }
}
/// Read a packet from the stream, then if necessary decrypt it, decompress
/// it, and split it.
pub fn try_read_raw_packet<R>(
    stream: &mut R,
    buffer: &mut Cursor<Vec<u8>>,
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbDec>,
) -> Result<Option<Box<[u8]>>, Box<ReadPacketError>>
where
    R: AsyncRead + Unpin + Send + Sync,
{
    loop {
        if let Some(buf) = read_raw_packet_from_buffer::<R>(buffer, compression_threshold)? {
            // we got a full packet!!
            return Ok(Some(buf));
        };
        buffer.get_mut().reserve(4096);
        let old_len = buffer.get_ref().len();
        let Some(read) = future::block_on(future::poll_once(stream.read_buf(buffer.get_mut())))
        else {
            return Ok(None);
        };
        let read = read.map_err(ReadPacketError::from)?;
        if read == 0 {
            return Err(Box::new(ReadPacketError::ConnectionClosed));
        }
        if let Some(cipher) = cipher {
            // network-safe: old_len was the buffer length before the read
            // appended to it
            let new_data = &mut buffer.get_mut()[old_len..];
            azalea_crypto::decrypt_packet(cipher, new_data);
        }
    }
}

pub fn read_raw_packet_from_buffer<R>(
    buffer: &mut Cursor<Vec<u8>>,
    compression_threshold: Option<u32>,
) -> Result<Option<Box<[u8]>>, Box<ReadPacketError>>
where
    R: AsyncRead + Unpin + Send + Sync,
{
    // decode error hook: frame decode failures (bad length prefix or bad
    // compression)
    let Some(frame) = frame_splitter(buffer).map_err(|e| {
        record_decode_error(match e {
            FrameSplitterError::BadLength { .. } => DecodeErrorKind::FrameLength,
            _ => DecodeErrorKind::Frame,
        });
        ReadPacketError::from(e)
    })?
    else {
        // no full packet yet :(
        return Ok(None);
    };

    let buf = if let Some(compression_threshold) = compression_threshold {
        // network-safe: frame is a range parse_frame found in the buffer
        let decoded = compression_decoder(
            &mut Cursor::new(&buffer.get_ref()[frame]),
            compression_threshold,
        )
        .map_err(|e| {
            record_decode_error(e.kind());
            ReadPacketError::from(e)
        });
        reset_if_consumed(buffer);
        decoded?
    } else {
        // network-safe: frame is a range parse_frame found in the buffer
        let buf: Box<[u8]> = buffer.get_ref()[frame].into();
        reset_if_consumed(buffer);
        buf
    };

    if tracing::enabled!(tracing::Level::TRACE) {
        static DO_NOT_CUT_OFF_PACKET_LOGS: LazyLock<bool> = LazyLock::new(|| {
            env::var("AZALEA_DO_NOT_CUT_OFF_PACKET_LOGS")
                .map(|s| s == "1" || s == "true")
                .unwrap_or(false)
        });

        let buf_string: String = {
            if !*DO_NOT_CUT_OFF_PACKET_LOGS && buf.len() > 500 {
                // network-safe: only when buf.len() > 500
                let cut_off_buf = &buf[..500];
                format!("{cut_off_buf:?}...")
            } else {
                format!("{buf:?}")
            }
        };
        trace!("Reading packet with bytes: {buf_string}");
    };

    Ok(Some(buf))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use azalea_buf::AzBuf as _;

    use crate::{packets::game::ClientboundGamePacket, read::deserialize_packet};

    #[test]
    fn consumed_frames_leave_the_buffer_when_reads_end_mid_frame() {
        // Every socket read ends one byte into the next frame, so the cursor
        // never lands on the end of the buffer. The frames already split must
        // still leave the buffer.
        let mut buffer = Cursor::new(Vec::new());
        // Each frame is length 2, packet id 0 and one byte. The first byte of
        // the next frame (its length) comes with each read, the rest with the
        // read after it.
        buffer.get_mut().push(2);
        for _ in 0..100_000 {
            buffer.get_mut().extend_from_slice(&[0, 7, 2]);
            let mut n = 0;
            while let Some(frame) = super::parse_frame(&mut buffer).unwrap() {
                assert_eq!(&buffer.get_ref()[frame], &[0, 7]);
                n += 1;
            }
            assert_eq!(n, 1);
            assert!(
                buffer.get_ref().len() <= 64,
                "buffer holds {} bytes",
                buffer.get_ref().len()
            );
        }
    }

    #[test]
    fn consumed_frames_leave_the_buffer_when_reads_end_inside_a_length_prefix() {
        // 200-byte frames have a 2-byte length prefix (0xc8 0x01); every read
        // ends after its first byte, so splitting stops at the prefix
        let mut frame = vec![0xc8, 0x01];
        frame.extend(std::iter::repeat_n(7u8, 200));
        let mut buffer = Cursor::new(Vec::new());
        buffer.get_mut().push(frame[0]);
        for _ in 0..10_000 {
            buffer.get_mut().extend_from_slice(&frame[1..]);
            buffer.get_mut().push(frame[0]);
            let mut n = 0;
            while let Some(f) = super::parse_frame(&mut buffer).unwrap() {
                assert_eq!(f.len(), 200);
                n += 1;
            }
            assert_eq!(n, 1);
            assert!(
                buffer.get_ref().len() <= 8,
                "buffer holds {} bytes",
                buffer.get_ref().len()
            );
        }
    }

    #[test]
    fn the_capacity_of_a_big_frame_goes_when_reads_keep_ending_mid_frame() {
        // a 1 MiB frame, then small frames whose reads always end mid-frame
        let mut buffer = Cursor::new(Vec::new());
        let big = 1 << 20;
        let mut f = Vec::new();
        azalea_buf::AzBufVar::azalea_write_var(&(big as u32), &mut f).unwrap();
        f.extend(std::iter::repeat_n(1u8, big));
        f.push(2); // the next frame's length
        buffer.get_mut().extend_from_slice(&f);
        assert_eq!(super::parse_frame(&mut buffer).unwrap().unwrap().len(), big);
        for _ in 0..3 {
            buffer.get_mut().extend_from_slice(&[0, 7, 2]);
            while super::parse_frame(&mut buffer).unwrap().is_some() {}
        }
        assert!(
            buffer.get_ref().capacity() <= 64 << 10,
            "{}",
            buffer.get_ref().capacity()
        );
    }

    #[test]
    fn fuzzed_1() {
        // oom: checks for unbounded TagMap
        let _ = deserialize_packet::<ClientboundGamePacket>(&mut Cursor::new(
            [132, 1, 255, 255, 255, 255, 255].as_slice(),
        ));
    }
    #[test]
    fn fuzzed_2() {
        // oom: also checks for unbounded TagMap
        let _ = deserialize_packet::<ClientboundGamePacket>(&mut Cursor::new(
            [132, 1, 75, 0, 255, 255, 255, 255, 24, 0].as_slice(),
        ));
    }
    #[test]
    fn fuzzed_3() {
        // panic: integer overflow in HolderSet::azalea_read
        let _ = deserialize_packet::<ClientboundGamePacket>(&mut Cursor::new(
            [
                94, 44, 157, 38, 61, 37, 37, 37, 37, 37, 37, 65, 128, 128, 1, 1, 255, 252, 128,
                128, 128, 128, 128, 128, 128, 40, 0,
            ]
            .as_slice(),
        ));
    }
    #[test]
    fn fuzzed_4() {
        // memory leak in DataComponentPatch
        let _ = deserialize_packet::<ClientboundGamePacket>(&mut Cursor::new(
            [94, 94, 70, 52, 0, 6, 0].as_slice(),
        ));
    }
    #[test]
    fn fuzzed_5() {
        // also a memory leak in DataComponentPatch
        let _ = deserialize_packet::<ClientboundGamePacket>(&mut Cursor::new(
            [94, 94, 70, 52, 0, 6, 0, 6, 0].as_slice(),
        ));
    }
    #[test]
    fn fuzzed_6() {
        // memory leak in simdnbt
        let _ = simdnbt::owned::Nbt::azalea_read(&mut Cursor::new([10, 10, 0, 0, 0].as_slice()));
    }

    #[test]
    fn decode_errors_are_counted() {
        use crate::decode_errors::decode_errors;

        // other tests in this crate decode bad data too and the counters are
        // global, so only check that ours went up
        let before = decode_errors();
        // 200 isn't a clientbound game packet id in 1.21.4 (there are 131)
        let res =
            deserialize_packet::<ClientboundGamePacket>(&mut Cursor::new([0xc8, 0x01].as_slice()));
        assert!(res.is_err());
        let after = decode_errors();
        assert!(after.unknown_packet_id > before.unknown_packet_id);

        // keep alive (0x27) with a truncated u64 id
        let res = deserialize_packet::<ClientboundGamePacket>(&mut Cursor::new(
            [0x27, 1, 2, 3].as_slice(),
        ));
        assert!(res.is_err());
        assert!(decode_errors().packet_body > after.packet_body);

        // a compressed frame that claims an uncompressed size below the
        // compression threshold
        let before = decode_errors();
        let mut buffer = Cursor::new(vec![2, 1, 0]);
        let res = super::read_raw_packet_from_buffer::<tokio::io::Empty>(&mut buffer, Some(256));
        assert!(res.is_err());
        assert!(decode_errors().frame > before.frame);
    }

    fn varint(n: u32) -> Vec<u8> {
        use azalea_buf::AzBufVar;
        let mut v = Vec::new();
        n.azalea_write_var(&mut v).unwrap();
        v
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        use std::io::Read;
        let mut out = Vec::new();
        flate2::bufread::ZlibEncoder::new(data, flate2::Compression::best())
            .read_to_end(&mut out)
            .unwrap();
        out
    }

    #[test]
    fn frame_length_prefix_is_checked_before_buffering() {
        use super::{MAX_FRAME_LENGTH, parse_frame};

        // a 3-byte prefix with the continuation bit on its last byte is a
        // frame error at once, with nothing more buffered
        let before = decode_errors();
        let mut buffer = Cursor::new(vec![0x80, 0x80, 0x80]);
        let res = super::read_raw_packet_from_buffer::<tokio::io::Empty>(&mut buffer, None);
        assert!(res.is_err());
        assert!(decode_errors().frame_length > before.frame_length);
        // two prefix bytes so far: need more
        assert!(
            parse_frame(&mut Cursor::new(vec![0x80, 0x80]))
                .unwrap()
                .is_none()
        );
        // the longest frame (2^21 - 1 bytes, prefix ff ff 7f) is fine once
        // it's all there, and waits until then
        let mut data = vec![0xff, 0xff, 0x7f];
        data.extend(std::iter::repeat_n(7u8, MAX_FRAME_LENGTH - 1));
        assert!(
            parse_frame(&mut Cursor::new(data.clone()))
                .unwrap()
                .is_none()
        );
        data.push(7);
        let frame = parse_frame(&mut Cursor::new(data)).unwrap().unwrap();
        assert_eq!(frame.len(), MAX_FRAME_LENGTH);
    }

    use crate::decode_errors::decode_errors;

    #[test]
    fn decompressed_size_at_the_limit() {
        use super::{DecompressionError, MAXIMUM_UNCOMPRESSED_LENGTH, compression_decoder};
        let max = MAXIMUM_UNCOMPRESSED_LENGTH as usize;

        // exactly the maximum
        let mut frame = varint(max as u32);
        frame.extend(zlib(&vec![0; max]));
        let out = compression_decoder(&mut Cursor::new(&frame[..]), 256).unwrap();
        assert_eq!(out.len(), max);

        // declaring one byte more is an error before inflating
        let mut frame = varint(max as u32 + 1);
        frame.extend(zlib(&vec![0; max + 1]));
        let e = compression_decoder(&mut Cursor::new(&frame[..]), 256).unwrap_err();
        assert!(matches!(
            e,
            DecompressionError::AboveCompressionThreshold { .. }
        ));

        // less data than declared
        let mut frame = varint(1000);
        frame.extend(zlib(&[1; 999]));
        let e = compression_decoder(&mut Cursor::new(&frame[..]), 256).unwrap_err();
        assert!(matches!(
            e,
            DecompressionError::SizeMismatch {
                actual: 999,
                declared: 1000
            }
        ));
    }

    #[test]
    fn zip_bomb_is_inflated_only_to_the_declared_size_plus_one() {
        use super::{DecompressionError, compression_decoder};

        // 64 MiB of zeros in about 64 KiB of zlib, declared as 300 bytes
        let bomb = zlib(&vec![0; 64 << 20]);
        assert!(bomb.len() < 128 << 10);
        let mut frame = varint(300);
        frame.extend(&bomb);
        let start = std::time::Instant::now();
        let e = compression_decoder(&mut Cursor::new(&frame[..]), 256).unwrap_err();
        // inflating stopped one byte past the declared size
        assert!(
            matches!(
                e,
                DecompressionError::SizeMismatch {
                    actual: 301,
                    declared: 300
                }
            ),
            "{e:?}"
        );
        assert!(start.elapsed() < std::time::Duration::from_millis(100));

        // and it's counted as a decompressed size error
        let before = decode_errors();
        let mut framed = varint(frame.len() as u32);
        framed.extend(&frame);
        let res = super::read_raw_packet_from_buffer::<tokio::io::Empty>(
            &mut Cursor::new(framed),
            Some(256),
        );
        assert!(res.is_err());
        assert!(decode_errors().decompressed_size > before.decompressed_size);
    }

    /// The decoder before the reusable inflate state (a `ZlibDecoder` per
    /// frame, read through `take(n + 1)` to the end), as the reference.
    fn reference_decoder(frame: &[u8], threshold: u32) -> Result<Vec<u8>, String> {
        use std::io::Read;

        use azalea_buf::AzBufVar;
        let mut stream = Cursor::new(frame);
        let n = u32::azalea_read_var(&mut stream).map_err(|_| "length".to_owned())?;
        if n == 0 {
            return Ok(frame[stream.position() as usize..].to_vec());
        }
        if n < threshold {
            return Err("below".into());
        }
        if n > super::MAXIMUM_UNCOMPRESSED_LENGTH {
            return Err("above".into());
        }
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(stream)
            .take(n as u64 + 1)
            .read_to_end(&mut out)
            .map_err(|_| "io".to_owned())?;
        if out.len() != n as usize {
            return Err(format!("mismatch {} {n}", out.len()));
        }
        Ok(out)
    }

    fn decode(frame: &[u8], threshold: u32) -> Result<Vec<u8>, String> {
        use super::{DecompressionError as E, compression_decoder};
        compression_decoder(&mut Cursor::new(frame), threshold)
            .map(|b| b.into_vec())
            .map_err(|e| match e {
                E::LengthReadError { .. } => "length".to_owned(),
                E::BelowCompressionThreshold { .. } => "below".into(),
                E::AboveCompressionThreshold { .. } => "above".into(),
                E::Io { .. } => "io".into(),
                E::SizeMismatch { actual, declared } => format!("mismatch {actual} {declared}"),
            })
    }

    #[test]
    fn the_reused_inflate_state_decodes_as_a_fresh_decoder() {
        // payloads: compressible, incompressible, around the 1 MiB
        // preallocation
        let mut seed = 0x2b2b_u64;
        let mut noise = |len: usize| -> Vec<u8> {
            (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect()
        };
        let mut payloads: Vec<Vec<u8>> = vec![
            vec![7; 256],
            (0..20_000u32).map(|i| (i % 7 + i / 1000) as u8).collect(),
            noise(300),
            noise(70_000),
            vec![1; (1 << 20) - 1],
            vec![2; 1 << 20],
            vec![3; (1 << 20) + 1],
            vec![4; 3 << 20],
        ];
        payloads.push(noise(5_000));
        let mut cases: Vec<Vec<u8>> = Vec::new();
        for p in &payloads {
            let z = zlib(p);
            // declared exactly, one short, one long
            for declared in [p.len() as u32, p.len() as u32 - 1, p.len() as u32 + 1] {
                let mut f = varint(declared);
                f.extend(&z);
                cases.push(f);
            }
            // trailing garbage after the stream
            let mut f = varint(p.len() as u32);
            f.extend(&z);
            f.extend([0xde, 0xad, 0xbe, 0xef]);
            cases.push(f);
        }
        // every truncation and a flipped bit at every byte of two small frames
        for p in [&payloads[0], &payloads[2]] {
            let mut f = varint(p.len() as u32);
            let head = f.len();
            f.extend(zlib(p));
            for cut in head..f.len() {
                cases.push(f[..cut].to_vec());
            }
            for i in head..f.len() {
                for bit in [0x01, 0x80] {
                    let mut g = f.clone();
                    g[i] ^= bit;
                    cases.push(g);
                }
            }
        }
        // a state left mid-stream by an error must not leak into the next
        // frame: run every case twice, interleaved with a valid frame
        let valid = cases[0].clone();
        for (i, c) in cases.iter().enumerate() {
            for _ in 0..2 {
                assert_eq!(decode(c, 256), reference_decoder(c, 256), "case {i}");
                assert_eq!(decode(&valid, 256), reference_decoder(&valid, 256));
            }
        }
    }
}

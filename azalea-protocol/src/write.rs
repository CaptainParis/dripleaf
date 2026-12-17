//! Write packets to a stream.

use std::{cell::RefCell, fmt::Debug, io};

use azalea_buf::AzBufVar;
use azalea_crypto::Aes128CfbEnc;
use flate2::{Compress, Compression, FlushCompress, Status};
use thiserror::Error;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tracing::trace;

use crate::{packets::ProtocolPacket, read::MAXIMUM_UNCOMPRESSED_LENGTH};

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

pub fn serialize_packet<P: ProtocolPacket + Debug>(
    packet: &P,
) -> Result<Box<[u8]>, PacketEncodeError> {
    let mut buf = Vec::new();
    packet.id().azalea_write_var(&mut buf)?;
    packet.write(&mut buf)?;
    if buf.len() > MAXIMUM_UNCOMPRESSED_LENGTH as usize {
        return Err(PacketEncodeError::TooBig {
            actual: buf.len(),
            maximum: MAXIMUM_UNCOMPRESSED_LENGTH as usize,
            packet_string: format!("{packet:?}"),
        });
    }
    Ok(buf.into_boxed_slice())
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
    let network_packet = encode_to_network_packet(raw_packet, compression_threshold, cipher);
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
    for raw_packet in raw_packets {
        encode_into(&mut buffer, raw_packet, compression_threshold, cipher);
    }
    stream.write_all(&buffer).await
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
        f(&slot.out)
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

pub fn encode_to_network_packet(
    raw_packet: &[u8],
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbEnc>,
) -> Vec<u8> {
    let mut out = Vec::new();
    encode_into(&mut out, raw_packet, compression_threshold, cipher);
    out
}

pub(crate) fn encode_into(
    out: &mut Vec<u8>,
    raw_packet: &[u8],
    compression_threshold: Option<u32>,
    cipher: &mut Option<Aes128CfbEnc>,
) {
    trace!("Writing raw packet: {raw_packet:?}");
    let start = out.len();
    if let Some(threshold) = compression_threshold
        && raw_packet.len() >= threshold as usize
    {
        with_compressed(raw_packet, |compressed| {
            // network-safe: writing into a Vec can't fail
            let _ = ((varint_len(raw_packet.len() as u32) + compressed.len()) as u32)
                .azalea_write_var(out);
            let _ = (raw_packet.len() as u32).azalea_write_var(out);
            out.extend_from_slice(compressed);
        });
    } else {
        let inner_len = match compression_threshold {
            Some(_) => 1 + raw_packet.len(),
            None => raw_packet.len(),
        };
        // network-safe: writing into a Vec can't fail
        let _ = (inner_len as u32).azalea_write_var(out);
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

    use super::{compression_encoder, encode_to_network_packet};
    use crate::read::{compression_decoder, read_raw_packet_from_buffer};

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
            let framed = encode_to_network_packet(data, Some(256), &mut None);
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
}

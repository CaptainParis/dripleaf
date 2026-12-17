use std::{
    io::{self, Cursor, Write},
    ops::Deref,
    str::FromStr,
    sync::Arc,
};

use azalea_buf::{AzBuf, BufReadError};
use azalea_core::{
    decode_errors::{DecodeErrorKind, record_decode_error},
    heightmap_kind::HeightmapKind,
};
use azalea_protocol_macros::ClientboundGamePacket;
use azalea_registry::builtin::BlockEntityKind;
use simdnbt::owned::{Nbt, NbtCompound};
use tracing::warn;

use super::c_light_update::ClientboundLightUpdatePacketData;

#[derive(AzBuf, ClientboundGamePacket, Clone, Debug, PartialEq)]
pub struct ClientboundLevelChunkWithLight {
    // this can't be a ChunkPos since that reads z first and then x
    pub x: i32,
    pub z: i32,
    pub chunk_data: ClientboundLevelChunkPacketData,
    pub light_data: ClientboundLightUpdatePacketData,
}

#[derive(AzBuf, Clone, Debug, PartialEq)]
pub struct ClientboundLevelChunkPacketData {
    pub heightmaps: Heightmaps,
    /// The raw chunk sections.
    ///
    /// We can't parse the data in `azalea-protocol` because sometimes we want
    /// to skip parsing this.
    ///
    /// This is an Arc because it's often very big and we want it to be cheap to
    /// clone.
    pub data: Arc<Box<[u8]>>,
    pub block_entities: Vec<BlockEntity>,
}

/// The chunk's heightmaps.
///
/// In 1.21.4 these are sent as an NBT compound that maps each kind's name
/// (like `MOTION_BLOCKING`) to a long array.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Heightmaps(pub Vec<(HeightmapKind, Box<[u64]>)>);

impl Deref for Heightmaps {
    type Target = [(HeightmapKind, Box<[u64]>)];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

fn read_heightmaps_fast(buf: &mut Cursor<&[u8]>) -> Option<Heightmaps> {
    azalea_buf::nbt::check_network_nbt(buf).ok()?;
    if u8::azalea_read(buf).ok()? != 10 {
        return None;
    }
    let mut heightmaps = Vec::with_capacity(6);
    loop {
        let id = u8::azalea_read(buf).ok()?;
        if id == 0 {
            break;
        }
        if id != 12 {
            return None;
        }
        let name_len = u16::azalea_read(buf).ok()? as usize;
        let name_start = (buf.position() as usize).min(buf.get_ref().len());
        let name_bytes = buf.get_ref().get(name_start..name_start + name_len)?;
        let kind = std::str::from_utf8(name_bytes)
            .ok()
            .and_then(|name| HeightmapKind::from_str(name).ok())?;
        buf.set_position((name_start + name_len) as u64);
        let len = i32::azalea_read(buf).ok()?;
        if len < 0 {
            return None;
        }
        let mut data = Vec::with_capacity(len as usize);
        for _ in 0..len {
            data.push(i64::azalea_read(buf).ok()? as u64);
        }
        let data: Box<[u64]> = data.into_boxed_slice();
        heightmaps.push((kind, data));
    }
    Some(Heightmaps(heightmaps))
}

impl AzBuf for Heightmaps {
    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        let start = buf.position();
        if let Some(heightmaps) = read_heightmaps_fast(buf) {
            return Ok(heightmaps);
        }
        buf.set_position(start);
        let compound = NbtCompound::azalea_read(buf)?;
        let mut heightmaps = Vec::new();
        for (name, tag) in compound.iter() {
            let name = name.to_str();
            let Ok(kind) = HeightmapKind::from_str(&name) else {
                warn!("Unknown heightmap kind {name:?}");
                record_decode_error(DecodeErrorKind::Chunk);
                continue;
            };
            let Some(data) = tag.long_array() else {
                return Err(BufReadError::Custom(format!(
                    "Heightmap {name} is not a long array"
                )));
            };
            heightmaps.push((kind, data.iter().map(|&n| n as u64).collect()));
        }
        Ok(Heightmaps(heightmaps))
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        10u8.azalea_write(buf)?;
        for (kind, data) in self.iter() {
            let name = kind.as_str();
            12u8.azalea_write(buf)?;
            (name.len() as u16).azalea_write(buf)?;
            buf.write_all(name.as_bytes())?;
            (data.len() as i32).azalea_write(buf)?;
            for &n in data.iter() {
                (n as i64).azalea_write(buf)?;
            }
        }
        0u8.azalea_write(buf)?;
        Ok(())
    }
}

#[derive(AzBuf, Clone, Debug, PartialEq)]
pub struct BlockEntity {
    pub packed_xz: u8,
    pub y: u16,
    pub kind: BlockEntityKind,
    pub data: Nbt,
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use azalea_buf::AzBuf as _;

    use super::{HeightmapKind, Heightmaps};

    #[test]
    fn heightmaps_roundtrip_and_unknown_kind_skipped() {
        let heightmaps = Heightmaps(vec![
            (
                HeightmapKind::MotionBlocking,
                vec![1u64, 2, u64::MAX].into_boxed_slice(),
            ),
            (
                HeightmapKind::WorldSurface,
                vec![3u64].into_boxed_slice(),
            ),
        ]);
        let mut buf = Vec::new();
        heightmaps.azalea_write(&mut buf).unwrap();
        let mut cursor = Cursor::new(&buf[..]);
        assert_eq!(Heightmaps::azalea_read(&mut cursor).unwrap(), heightmaps);
        assert_eq!(cursor.position() as usize, buf.len());

        let mut with_unknown = vec![10u8, 12, 0, 3, b'X', b'Y', b'Z'];
        with_unknown.extend_from_slice(&1i32.to_be_bytes());
        with_unknown.extend_from_slice(&9i64.to_be_bytes());
        with_unknown.extend_from_slice(&buf[1..]);
        let mut cursor = Cursor::new(&with_unknown[..]);
        assert_eq!(
            Heightmaps::azalea_read(&mut cursor).unwrap(),
            heightmaps
        );
    }
}

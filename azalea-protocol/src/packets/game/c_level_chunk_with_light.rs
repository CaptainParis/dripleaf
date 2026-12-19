use std::{
    io::{self, Cursor, Write},
    ops::Deref,
    str::FromStr,
    sync::Arc,
};

use azalea_buf::{AzBuf, BufReadError, limits::NBT_QUOTA};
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
    pub data: Arc<[u8]>,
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

/// What vanilla's `NbtAccounter` counts for an empty compound, for each of
/// its entries (before two per UTF-16 unit of the key), for a key it didn't
/// hold yet, and for an array (before the size of its elements). These are
/// the numbers of [`azalea_buf::nbt::check_network_nbt`].
const NBT_COMPOUND_COST: u64 = 48;
const NBT_ENTRY_COST: u64 = 28;
const NBT_NEW_KEY_COST: u64 = 36;
const NBT_ARRAY_COST: u64 = 24;

/// Split `n` bytes off the front of `rest`, if it has that many.
fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (taken, after) = rest.split_at_checked(n)?;
    *rest = after;
    Some(taken)
}

/// Read heightmaps of the shape every server sends (a compound of long
/// arrays, each named after a known kind) without building the NBT.
///
/// `None` is anything else, which the caller reads again as NBT with all
/// its checks. That includes heightmaps past vanilla's NBT quota: the
/// arrays are accounted here as the checker would, in the same pass that
/// reads them, and nothing is allocated for longs that aren't in the
/// buffer.
fn read_heightmaps_fast(buf: &mut Cursor<&[u8]>) -> Option<Heightmaps> {
    let data = *buf.get_ref();
    let mut rest = data.get(usize::try_from(buf.position()).ok()?..)?;
    if take(&mut rest, 1)? != [10] {
        return None;
    }
    let mut usage = NBT_COMPOUND_COST;
    // the kinds read so far, a bit each
    let mut seen = 0u8;
    let mut heightmaps = Vec::with_capacity(HeightmapKind::ALL.len());
    loop {
        match take(&mut rest, 1)? {
            [0] => break,
            [12] => {}
            _ => return None,
        }
        let name_len = u16::from_be_bytes(take(&mut rest, 2)?.try_into().ok()?);
        let name = take(&mut rest, usize::from(name_len))?;
        let kind = HeightmapKind::ALL
            .into_iter()
            .find(|kind| kind.as_str().as_bytes() == name)?;
        // the names of the kinds are ASCII, so a byte is a UTF-16 unit
        usage += NBT_ENTRY_COST + 2 * u64::from(name_len);
        // a key seen before replaces its value and isn't accounted again
        let bit = 1 << kind as u8;
        if seen & bit == 0 {
            seen |= bit;
            usage += NBT_NEW_KEY_COST;
        }

        let len = i32::from_be_bytes(take(&mut rest, 4)?.try_into().ok()?);
        let len = usize::try_from(len).ok()?;
        // the longs are taken before the array is allocated, so its size is
        // bounded by the size of the packet
        let longs = take(&mut rest, len.checked_mul(8)?)?;
        usage += NBT_ARRAY_COST + longs.len() as u64;
        if usage > NBT_QUOTA {
            return None;
        }
        // `longs` is a multiple of 8 bytes, so nothing is left over
        let data = longs
            .as_chunks::<8>()
            .0
            .iter()
            .map(|long| u64::from_be_bytes(*long))
            .collect();
        heightmaps.push((kind, data));
    }
    buf.set_position((data.len() - rest.len()) as u64);
    Some(Heightmaps(heightmaps))
}

impl AzBuf for Heightmaps {
    const MIN_ENCODED_SIZE: usize = 1; // the type id of the NBT tag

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
                return Err(BufReadError::Custom(
                    format!("Heightmap {name} is not a long array").into(),
                ));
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
    /// The position in the chunk: `(x << 4) | z`.
    pub packed_xz: u8,
    /// The world height. A signed short as in vanilla
    /// (`ClientboundLevelChunkPacketData.BlockEntityInfo`), so it's negative
    /// below y=0.
    pub y: i16,
    pub kind: BlockEntityKind,
    pub data: Nbt,
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use azalea_buf::{AzBuf as _, nbt::check_network_nbt};

    use super::{BlockEntity, HeightmapKind, Heightmaps, NbtCompound, read_heightmaps_fast};

    /// The NBT of one heightmap that says it has `declared` longs and has
    /// `longs` of them.
    fn one_heightmap(kind: HeightmapKind, declared: i32, longs: usize) -> Vec<u8> {
        let name = kind.as_str();
        let mut nbt = vec![10u8, 12];
        nbt.extend_from_slice(&(name.len() as u16).to_be_bytes());
        nbt.extend_from_slice(name.as_bytes());
        nbt.extend_from_slice(&declared.to_be_bytes());
        nbt.resize(nbt.len() + longs * 8, 0x11);
        nbt.push(0);
        nbt
    }

    /// Whether the fast path took the NBT, after checking that it agrees
    /// with the checked path: it takes nothing the checker refuses, and what
    /// it takes is what the slow path reads.
    fn fast_path_takes(nbt: &[u8]) -> bool {
        let mut cursor = Cursor::new(nbt);
        let fast = read_heightmaps_fast(&mut cursor);
        if let Some(fast) = &fast {
            check_network_nbt(&Cursor::new(nbt)).expect("the checker refuses it");
            assert_eq!(cursor.position() as usize, nbt.len());
            let compound = NbtCompound::azalea_read(&mut Cursor::new(nbt)).unwrap();
            let slow: Vec<(String, Vec<u64>)> = compound
                .iter()
                .map(|(name, tag)| {
                    let longs = tag.long_array().unwrap();
                    (name.to_string(), longs.iter().map(|&n| n as u64).collect())
                })
                .collect();
            let fast: Vec<(String, Vec<u64>)> = fast
                .iter()
                .map(|(kind, data)| (kind.to_string(), data.to_vec()))
                .collect();
            assert_eq!(fast, slow);
        }
        fast.is_some()
    }

    #[test]
    fn the_fast_path_stops_at_the_nbt_quota() {
        // 48 for the compound, 28 + 2 * 15 for the entry, 36 for its key and
        // 24 for the array leave room for 262123 longs
        let kind = HeightmapKind::MotionBlocking;
        let fits = 262_123;
        let at_quota = one_heightmap(kind, fits, fits as usize);
        assert!(fast_path_takes(&at_quota));
        let over_quota = one_heightmap(kind, fits + 1, fits as usize + 1);
        assert!(!fast_path_takes(&over_quota));
        assert!(check_network_nbt(&Cursor::new(&over_quota[..])).is_err());
        assert!(Heightmaps::azalea_read(&mut Cursor::new(&over_quota[..])).is_err());
    }

    #[test]
    fn the_fast_path_allocates_nothing_for_longs_that_are_not_there() {
        let kind = HeightmapKind::WorldSurface;
        for declared in [i32::MAX, 1 << 28, 38, -1, i32::MIN] {
            let nbt = one_heightmap(kind, declared, 37);
            assert!(!fast_path_takes(&nbt), "{declared}");
            assert!(Heightmaps::azalea_read(&mut Cursor::new(&nbt[..])).is_err());
        }
        // cut anywhere, it's an error and not a panic
        let whole = one_heightmap(kind, 37, 37);
        assert!(fast_path_takes(&whole));
        for len in 0..whole.len() {
            assert!(!fast_path_takes(&whole[..len]), "{len}");
            assert!(Heightmaps::azalea_read(&mut Cursor::new(&whole[..len])).is_err());
        }
    }

    #[test]
    fn the_fast_path_leaves_other_shapes_to_the_nbt_reader() {
        // an int array under a known name
        let mut int_array = vec![10u8, 11, 0, 11];
        int_array.extend_from_slice(b"OCEAN_FLOOR");
        int_array.extend_from_slice(&0i32.to_be_bytes());
        int_array.push(0);
        assert!(!fast_path_takes(&int_array));
        assert!(Heightmaps::azalea_read(&mut Cursor::new(&int_array[..])).is_err());

        // an empty tag in place of the compound
        assert!(!fast_path_takes(&[0]));
        assert!(Heightmaps::azalea_read(&mut Cursor::new(&[0u8][..])).is_err());

        // a kind sent twice is read twice, and accounted as one key
        let kind = HeightmapKind::OceanFloor;
        let mut twice = one_heightmap(kind, 2, 2);
        twice.pop();
        twice.extend_from_slice(&one_heightmap(kind, 1, 1)[1..]);
        assert!(fast_path_takes(&twice));
        let read = Heightmaps::azalea_read(&mut Cursor::new(&twice[..])).unwrap();
        assert_eq!(read.len(), 2);
    }

    /// The y of a block entity below y=0 reads as a negative number, not as
    /// a height above 65000.
    #[test]
    fn block_entity_y_is_signed() {
        let below_zero = BlockEntity {
            packed_xz: (3 << 4) | 5,
            y: -60,
            kind: azalea_registry::builtin::BlockEntityKind::Sign,
            data: simdnbt::owned::Nbt::None,
        };
        let mut buf = Vec::new();
        below_zero.azalea_write(&mut buf).unwrap();
        assert_eq!(&buf[..3], &[(3 << 4) | 5, 0xff, 0xc4]);
        let read = BlockEntity::azalea_read(&mut Cursor::new(&buf[..])).unwrap();
        assert_eq!(read, below_zero);
        assert_eq!(i32::from(read.y), -60);
    }

    #[test]
    fn heightmaps_roundtrip_and_unknown_kind_skipped() {
        let heightmaps = Heightmaps(vec![
            (
                HeightmapKind::MotionBlocking,
                vec![1u64, 2, u64::MAX].into_boxed_slice(),
            ),
            (HeightmapKind::WorldSurface, vec![3u64].into_boxed_slice()),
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
        assert_eq!(Heightmaps::azalea_read(&mut cursor).unwrap(), heightmaps);
    }
}

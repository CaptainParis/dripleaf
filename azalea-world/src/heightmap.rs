use azalea_block::BlockState;
use azalea_core::{
    decode_errors::{DecodeErrorKind, record_decode_error},
    heightmap_kind::HeightmapKind as HeightmapKind_,
    math,
    position::{ChunkBlockPos, ChunkSectionBlockPos},
};
use azalea_registry::tags::blocks::LEAVES;
use tracing::warn;

use crate::{BitStorage, Section, chunk::section_index};

// TODO: when removing this deprecated marker, also rename `HeightmapKind_` back
// to `HeightmapKind`.
#[deprecated = "moved to `azalea_core::heightmap_kind::HeightmapKind`."]
pub type HeightmapKind = azalea_core::heightmap_kind::HeightmapKind;

#[derive(Clone, Debug)]
pub struct Heightmap {
    pub data: BitStorage,
    pub min_y: i32,
    pub kind: HeightmapKind_,
}

/// The number of columns in a chunk, each with one height.
const COLUMNS: usize = 16 * 16;

fn blocks_motion(block_state: BlockState) -> bool {
    // TODO
    !block_state.is_air()
}

fn motion_blocking(block_state: BlockState) -> bool {
    // TODO
    !block_state.is_air()
        || block_state
            .property::<azalea_block::properties::Waterlogged>()
            .unwrap_or_default()
}

pub fn is_heightmap_opaque(heightmap: HeightmapKind_, block_state: BlockState) -> bool {
    let registry_block = block_state.as_block_kind();
    type K = HeightmapKind_;
    match heightmap {
        K::WorldSurfaceWg => !block_state.is_air(),
        K::WorldSurface => !block_state.is_air(),
        K::OceanFloorWg => blocks_motion(block_state),
        K::OceanFloor => blocks_motion(block_state),
        K::MotionBlocking => motion_blocking(block_state),
        K::MotionBlockingNoLeaves => {
            motion_blocking(block_state) && !LEAVES.contains(&registry_block)
        }
    }
}

impl Heightmap {
    /// A heightmap of a world `dimension_height` blocks tall, from the longs
    /// the server sent. Data of the wrong length is ignored (every column
    /// then starts at `min_y`) and counted as a
    /// [`DecodeErrorKind::Chunk`] decode error.
    pub fn new(kind: HeightmapKind_, dimension_height: u32, min_y: i32, data: Box<[u64]>) -> Self {
        // `Mth.ceillog2(height + 1)`: 0 for a height of 0, at most 32
        let bits = math::ceil_log2(dimension_height.saturating_add(1)) as usize;
        let expected = match 64usize.checked_div(bits) {
            // bits is at most 32, so there are at least 2 heights per long
            Some(per_word) if per_word > 0 => COLUMNS.div_ceil(per_word),
            // no bits: a world without height has nothing to store
            _ => 0,
        };
        let data = if data.len() == expected {
            data
        } else {
            warn!(
                "Ignoring heightmap data, size does not match; expected: {}, got: {}",
                expected,
                data.len()
            );
            record_decode_error(DecodeErrorKind::Chunk);
            vec![0; expected].into()
        };
        let bit_storage = BitStorage::new(bits, COLUMNS, Some(data))
            // network-safe: bits is 0..=32 (ceil_log2 of a u32), and the data
            // has the length that goes with it: none for 0 bits, which
            // BitStorage takes as a storage of zeros
            .expect("valid bit storage");
        Self {
            kind,
            data: bit_storage,
            min_y,
        }
    }

    pub fn get_index(x: u8, z: u8) -> usize {
        (x as usize) + (z as usize) * 16
    }

    pub fn get_first_available_at_index(&self, index: usize) -> i32 {
        // the stored height is what the server sent (up to 32 bits in a
        // world of an absurd height), so the sum is clamped, not overflowed
        let y = self.data.get(index) as i64 + i64::from(self.min_y);
        y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    }

    pub fn get_first_available(&self, x: u8, z: u8) -> i32 {
        self.get_first_available_at_index(Self::get_index(x, z))
    }

    /// Set the first available y of a column. A `height` outside the world
    /// is clamped into it: below `min_y` it is stored as `min_y` (it used to
    /// wrap to a huge height), and above the top as the top.
    pub fn set_height(&mut self, x: u8, z: u8, height: i32) {
        let relative = (i64::from(height) - i64::from(self.min_y)).max(0) as u64;
        self.data
            .set(Self::get_index(x, z), relative.min(self.data.max_value()));
    }

    /// Updates the heightmap with the given block state at the given position.
    pub fn update(
        &mut self,
        pos: &ChunkBlockPos,
        block_state: BlockState,
        sections: &[Section],
    ) -> bool {
        let first_available_y = self.get_first_available(pos.x, pos.z);
        if pos.y <= first_available_y.saturating_sub(2) {
            return false;
        }
        if is_heightmap_opaque(self.kind, block_state) {
            // increase y
            if pos.y >= first_available_y {
                self.set_height(pos.x, pos.z, pos.y.saturating_add(1));
                return true;
            }
        } else if first_available_y.saturating_sub(1) == pos.y {
            if pos.y >= self.min_y {
                // not past the sections there are: a y far above them would
                // walk millions of missing sections
                let top_section = (section_index(pos.y, self.min_y) as usize)
                    .min(sections.len().saturating_sub(1));
                for sec_idx in (0..=top_section).rev() {
                    let Some(section) = sections.get(sec_idx) else {
                        continue;
                    };
                    if let Some(entries) = section.states.palette_entries()
                        && !entries.iter().any(|s| is_heightmap_opaque(self.kind, *s))
                    {
                        continue;
                    }
                    let sec_bottom = self.min_y + sec_idx as i32 * 16;
                    let hi = pos.y.saturating_sub(1).min(sec_bottom + 15);
                    for y in (sec_bottom..=hi).rev() {
                        let state = section.get_block_state(ChunkSectionBlockPos::new(
                            pos.x,
                            (y - sec_bottom) as u8,
                            pos.z,
                        ));
                        if is_heightmap_opaque(self.kind, state) {
                            self.set_height(pos.x, pos.z, y + 1);
                            return true;
                        }
                    }
                }
            }

            self.set_height(pos.x, pos.z, self.min_y);
            return true;
        }

        false
    }
}

#[cfg(test)]
mod tests {
    use azalea_registry::builtin::BlockKind;

    use super::*;

    const KIND: HeightmapKind_ = HeightmapKind_::WorldSurface;

    #[test]
    fn a_vanilla_heightmap_reads_what_the_server_sent() {
        // 384 blocks: 9 bits, 7 heights per long, 37 longs
        let mut longs = vec![0u64; 37];
        longs[0] = 70 | (384 << 9);
        let map = Heightmap::new(KIND, 384, -64, longs.into());
        assert_eq!(map.get_first_available(0, 0), 70 - 64);
        assert_eq!(map.get_first_available(1, 0), 384 - 64);
        assert_eq!(map.get_first_available(2, 0), -64);
    }

    /// The server sets a dimension's height. A height of 0 has no bits, and
    /// `BitStorage::new` refused that for data of any other length than
    /// none: an `expect` on it was a panic.
    #[test]
    fn a_world_without_height_does_not_panic() {
        for longs in [vec![], vec![1, 2, 3], vec![u64::MAX; 37]] {
            let mut map = Heightmap::new(KIND, 0, -64, longs.into());
            assert_eq!(map.get_first_available(15, 15), -64);
            map.set_height(3, 4, 100);
            assert_eq!(map.get_first_available(3, 4), -64);
            let stone = BlockKind::Stone.into();
            assert!(map.update(&ChunkBlockPos::new(1, -64, 1), stone, &[]));
            assert_eq!(map.get_first_available(1, 1), -64);
        }
    }

    /// `height + 1` overflowed for the largest height, and a stored height
    /// past `i32` plus `min_y` did too.
    #[test]
    fn the_tallest_world_does_not_overflow() {
        // 32 bits, 2 heights per long
        let map = Heightmap::new(KIND, u32::MAX, 100, vec![u64::MAX; 128].into());
        assert_eq!(map.get_first_available(0, 0), i32::MAX);
        let map = Heightmap::new(KIND, u32::MAX, -64, vec![5; 128].into());
        assert_eq!(map.get_first_available(0, 0), 5 - 64);
        // the wrong length for 32 bits
        let map = Heightmap::new(KIND, u32::MAX, -64, vec![5; 37].into());
        assert_eq!(map.get_first_available(0, 0), -64);
    }

    /// A height below the world wrapped to a huge one (`as u64` of a
    /// negative number, masked to the storage's bits).
    #[test]
    fn set_height_clamps_into_the_world() {
        let mut map = Heightmap::new(KIND, 384, -64, vec![0; 37].into());
        map.set_height(0, 0, 100);
        assert_eq!(map.get_first_available(0, 0), 100);
        map.set_height(0, 0, -65);
        assert_eq!(map.get_first_available(0, 0), -64);
        map.set_height(0, 0, i32::MIN);
        assert_eq!(map.get_first_available(0, 0), -64);
        // 9 bits hold up to 511
        map.set_height(0, 0, i32::MAX);
        assert_eq!(map.get_first_available(0, 0), 511 - 64);
        // the columns next to it are untouched
        assert_eq!(map.get_first_available(1, 0), -64);
    }

    /// An update far above the sections of the chunk returns at once: it
    /// used to look for 2^27 sections that aren't there.
    #[test]
    fn an_update_far_above_the_chunk_is_bounded() {
        let sections = vec![Section::default(); 24];
        let mut map = Heightmap::new(KIND, u32::MAX, -64, vec![0; 128].into());
        map.set_height(2, 2, i32::MAX);
        let air = BlockState::AIR;
        assert!(map.update(&ChunkBlockPos::new(2, i32::MAX - 1, 2), air, &sections));
        assert_eq!(map.get_first_available(2, 2), -64);
    }
}

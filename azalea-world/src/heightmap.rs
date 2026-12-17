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
    pub fn new(kind: HeightmapKind_, dimension_height: u32, min_y: i32, data: Box<[u64]>) -> Self {
        let bits = math::ceil_log2(dimension_height + 1);
        let expected = match 64usize.checked_div(bits as usize) {
            Some(per_word) if per_word > 0 => 256usize.div_ceil(per_word),
            _ => 0,
        };
        let data = if data.len() == expected {
            Some(data)
        } else {
            warn!(
                "Ignoring heightmap data, size does not match; expected: {}, got: {}",
                expected,
                data.len()
            );
            record_decode_error(DecodeErrorKind::Chunk);
            None
        };
        // network-safe: dimension heights are 16..=4064 (dimension type
        // bounds), so bits is 5..=12, and the data length was checked above
        let bit_storage = BitStorage::new(bits as usize, 16 * 16, data).expect("valid bit storage");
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
        self.data.get(index) as i32 + self.min_y
    }

    pub fn get_first_available(&self, x: u8, z: u8) -> i32 {
        self.get_first_available_at_index(Self::get_index(x, z))
    }

    pub fn set_height(&mut self, x: u8, z: u8, height: i32) {
        self.data
            .set(Self::get_index(x, z), (height - self.min_y) as u64);
    }

    /// Updates the heightmap with the given block state at the given position.
    pub fn update(
        &mut self,
        pos: &ChunkBlockPos,
        block_state: BlockState,
        sections: &[Section],
    ) -> bool {
        let first_available_y = self.get_first_available(pos.x, pos.z);
        if pos.y <= first_available_y - 2 {
            return false;
        }
        if is_heightmap_opaque(self.kind, block_state) {
            // increase y
            if pos.y >= first_available_y {
                self.set_height(pos.x, pos.z, pos.y + 1);
                return true;
            }
        } else if first_available_y - 1 == pos.y {
            if pos.y >= self.min_y {
                let top_section = section_index(pos.y, self.min_y) as usize;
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

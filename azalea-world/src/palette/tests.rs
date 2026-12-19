use azalea_block::BlockState;
use azalea_core::position::ChunkSectionBlockPos;

use super::*;

#[test]
fn test_resize_0_bits_to_1() {
    let mut palette_container = PalettedContainer::<BlockState>::new();

    assert_eq!(palette_container.bits_per_entry(), 0);
    assert_eq!(palette_container.get_at_index(0), BlockState::AIR);
    assert_eq!(palette_container.palette_kind(), PaletteKind::SingleValue);
    let block_state_1 = BlockState::try_from(1_u32).unwrap();
    palette_container.set_at_index(0, block_state_1);
    assert_eq!(palette_container.get_at_index(0), block_state_1);
    assert_eq!(palette_container.palette_kind(), PaletteKind::Linear);
}

#[test]
fn test_resize_0_bits_to_5() {
    let mut palette_container = PalettedContainer::<BlockState>::new();

    let set = |pc: &mut PalettedContainer<BlockState>, i, v: u32| {
        pc.set_at_index(i, BlockState::try_from(v).unwrap());
    };

    set(&mut palette_container, 0, 0); // 0 bits
    assert_eq!(palette_container.bits_per_entry(), 0);

    // block states: vanilla's linear palette always uses 4 bits
    set(&mut palette_container, 1, 1);
    assert_eq!(palette_container.bits_per_entry(), 4);

    set(&mut palette_container, 2, 2);
    assert_eq!(palette_container.bits_per_entry(), 4);
    set(&mut palette_container, 3, 3);

    set(&mut palette_container, 4, 4);
    assert_eq!(palette_container.bits_per_entry(), 4);
    set(&mut palette_container, 5, 5);
    set(&mut palette_container, 6, 6);
    set(&mut palette_container, 7, 7);

    set(&mut palette_container, 8, 8); // 4 bits
    assert_eq!(palette_container.bits_per_entry(), 4);
    set(&mut palette_container, 9, 9);
    set(&mut palette_container, 10, 10);
    set(&mut palette_container, 11, 11);
    set(&mut palette_container, 12, 12);
    set(&mut palette_container, 13, 13);
    set(&mut palette_container, 14, 14);
    set(&mut palette_container, 15, 15);
    assert_eq!(palette_container.bits_per_entry(), 4);

    set(&mut palette_container, 16, 16); // 5 bits
    assert_eq!(palette_container.bits_per_entry(), 5);
}

#[test]
fn test_coords_from_index() {
    let palette_container = PalettedContainer::<BlockState>::new();

    for x in 0..15 {
        for y in 0..15 {
            for z in 0..15 {
                assert_eq!(
                    palette_container.pos_from_index(
                        palette_container.index_from_pos(ChunkSectionBlockPos::new(x, y, z))
                    ),
                    ChunkSectionBlockPos::new(x, y, z)
                );
            }
        }
    }
}

#[test]
fn test_read_1_21_4_single_value_container() {
    // bits per entry 0, single value palette (state 1), long array length 0
    let bytes = [0u8, 1, 0];
    let mut buf = std::io::Cursor::new(&bytes[..]);
    let container = PalettedContainer::<BlockState>::read(&mut buf).unwrap();
    assert_eq!(buf.position(), bytes.len() as u64);
    assert_eq!(
        container.get_at_index(0),
        BlockState::try_from(1_u32).unwrap()
    );
}

#[test]
fn test_write_and_read_1_21_4_linear_container() {
    let mut container = PalettedContainer::<BlockState>::new();
    container.set_at_index(0, BlockState::try_from(1_u32).unwrap());
    container.set_at_index(5, BlockState::try_from(2_u32).unwrap());

    let mut bytes = Vec::new();
    container.write(&mut bytes).unwrap();
    // u8 bits, palette (varint len 3 + three varint ids), then the varint
    // length of the long array
    let longs = container.storage().unwrap().data.len();
    // 4 bits per entry, as vanilla's linear block state palette
    assert_eq!(longs, 256);
    assert_eq!(&bytes[..2], &[container.bits_per_entry(), 3]);
    assert_eq!(&bytes[5..7], &[0x80, 0x02]);
    assert_eq!(bytes.len(), 7 + longs * 8);

    let mut buf = std::io::Cursor::new(&bytes[..]);
    let read = PalettedContainer::<BlockState>::read(&mut buf).unwrap();
    assert_eq!(buf.position(), bytes.len() as u64);
    assert_eq!(read, container);
}

#[test]
fn test_read_container_with_wrong_data_length() {
    // like vanilla 1.21.4, a long array of the wrong size is read and ignored
    let bytes = [
        4u8, 2, 0, 1, 1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    ];
    let mut buf = std::io::Cursor::new(&bytes[..]);
    let container = PalettedContainer::<BlockState>::read(&mut buf).unwrap();
    assert_eq!(buf.position(), bytes.len() as u64);
    assert_eq!(container.get_at_index(0), BlockState::AIR);
}

#[test]
fn block_state_storage_bits_follow_vanilla() {
    // sent bits 1..=4 are a 4-bit linear palette, 9 and up the global
    // palette at ceillog2(block state count) bits, whatever was sent
    for (sent, storage) in [
        (0, 0),
        (1, 4),
        (3, 4),
        (4, 4),
        (5, 5),
        (8, 8),
        (9, 15),
        (200, 15),
    ] {
        assert_eq!(BlockState::storage_bits(sent, None), storage, "{sent}");
    }
    // a global container sent with 200 bits reads 15-bit storage
    let mut bytes = vec![200u8];
    // long array: 4096 * 15 bits in 4 values per long = 1024 longs
    bytes.extend([0x80, 0x08]);
    bytes.extend(std::iter::repeat_n(0, 1024 * 8));
    let mut buf = std::io::Cursor::new(&bytes[..]);
    let container = PalettedContainer::<BlockState>::read(&mut buf).unwrap();
    assert_eq!(buf.position() as usize, bytes.len());
    assert_eq!(container.bits_per_entry(), 15);
}

#[test]
fn biome_global_bits_come_from_the_registry_size() {
    use azalea_registry::data::Biome;
    assert_eq!(Biome::storage_bits(3, Some(65)), 3);
    assert_eq!(Biome::storage_bits(4, Some(65)), 7);
    assert_eq!(Biome::storage_bits(30, Some(65)), 7);
    assert_eq!(Biome::storage_bits(6, None), 6);
    // without the registry size, more than 32 bits is an error
    let bytes = [33u8, 0];
    assert!(PalettedContainer::<Biome>::read(&mut std::io::Cursor::new(&bytes[..])).is_err());
    let bytes = [255u8, 0];
    assert!(PalettedContainer::<Biome>::read(&mut std::io::Cursor::new(&bytes[..])).is_err());
}

#[test]
fn bad_palettes_are_errors() {
    // a linear palette (sent 4 bits) with 17 entries: LinearPalette holds 16
    let mut bytes = vec![4u8, 17];
    bytes.extend(1..=17u8);
    assert!(PalettedContainer::<BlockState>::read(&mut std::io::Cursor::new(&bytes[..])).is_err());
    // 16 entries are fine
    let mut bytes = vec![4u8, 16];
    bytes.extend(1..=16u8);
    bytes.extend([0x80, 0x02]);
    bytes.extend(std::iter::repeat_n(0, 256 * 8));
    assert!(PalettedContainer::<BlockState>::read(&mut std::io::Cursor::new(&bytes[..])).is_ok());
    // a palette entry that isn't a block state (byIdOrThrow)
    let mut bytes = vec![0u8];
    bytes.extend([0xff, 0xff, 0xff, 0x0f]);
    bytes.push(0);
    assert!(PalettedContainer::<BlockState>::read(&mut std::io::Cursor::new(&bytes[..])).is_err());
    // a long array length the bytes left can't hold
    let bytes = [4u8, 1, 1, 0xff, 0xff, 0x03];
    assert!(PalettedContainer::<BlockState>::read(&mut std::io::Cursor::new(&bytes[..])).is_err());
}

#[test]
fn resizing_past_the_hashmap_palette_uses_global_bits() {
    // 257 distinct states: linear (4), hashmap (5..=8), then global (15
    // bits, which holds every state id; 9 bits would not)
    let mut container = PalettedContainer::<BlockState>::new();
    for i in 0..257u32 {
        container.set_at_index(i as usize, BlockState::try_from(i * 100).unwrap());
    }
    assert_eq!(container.bits_per_entry(), 15);
    assert_eq!(container.palette_kind(), PaletteKind::Global);
    for i in 0..257u32 {
        assert_eq!(
            container.get_at_index(i as usize),
            BlockState::try_from(i * 100).unwrap()
        );
    }
}

// found by fuzzing paletted_container: a global biome palette read with a
// small registry has fewer storage bits than the global range starts at (3
// biomes: 2 bits). Written as is, the bits byte read back as a linear palette,
// so our own encoding didn't decode. Every container we read must write back
// to bytes that read the same.
#[test]
fn global_palette_with_few_storage_bits_round_trips() {
    use azalea_registry::data::Biome;
    for (registry_size, sent_bits) in [(3, 61u8), (2, 199), (4, 4), (1, 16)] {
        let input = [sent_bits, 0];
        let read = |data: &[u8]| {
            PalettedContainer::<Biome>::read_with_registry_size(
                &mut Cursor::new(data),
                Some(registry_size),
            )
        };
        let c = read(&input).unwrap();
        assert_eq!(c.palette_kind(), PaletteKind::Global);
        let mut bytes1 = Vec::new();
        c.write(&mut bytes1).unwrap();
        let again =
            read(&bytes1).unwrap_or_else(|e| panic!("{registry_size} {sent_bits}: {e} {bytes1:?}"));
        assert_eq!(again.palette_kind(), PaletteKind::Global);
        let mut bytes2 = Vec::new();
        again.write(&mut bytes2).unwrap();
        assert_eq!(bytes1, bytes2, "{registry_size} {sent_bits}");
    }
}

// A container holding one value keeps it inline, so the
// container is two words; every other container is boxed. The tests below
// compare it with the container as it was (`reference::OldPalettedContainer`)
// through the public API only: reads, writes, gets and sets.

use azalea_registry::data::Biome;

use super::reference::OldPalettedContainer;

#[test]
fn paletted_container_is_two_words() {
    assert!(
        size_of::<PalettedContainer<BlockState>>() <= 16,
        "{}",
        size_of::<PalettedContainer<BlockState>>()
    );
    assert!(
        size_of::<PalettedContainer<Biome>>() <= 16,
        "{}",
        size_of::<PalettedContainer<Biome>>()
    );
}

fn bytes_of<S: PalletedContainerKind>(c: &PalettedContainer<S>) -> Vec<u8> {
    let mut bytes = Vec::new();
    c.write(&mut bytes).unwrap();
    bytes
}

fn old_bytes_of<S: PalletedContainerKind>(c: &OldPalettedContainer<S>) -> Vec<u8> {
    let mut bytes = Vec::new();
    c.write(&mut bytes).unwrap();
    bytes
}

/// Every entry reads the same and both write the same bytes.
fn assert_same<S: PalletedContainerKind>(
    new: &PalettedContainer<S>,
    old: &OldPalettedContainer<S>,
    what: &str,
) {
    for i in 0..S::size() {
        assert_eq!(
            new.get_at_index(i),
            old.get_at_index(i),
            "{what}: index {i}"
        );
    }
    assert_eq!(bytes_of(new), old_bytes_of(old), "{what}: bytes");
}

/// Both readers give the same container (or both fail) and stop at the same
/// position; what was read writes back the same bytes, which read back equal
/// to what was read for both or neither.
fn assert_reads_same<S: PalletedContainerKind>(bytes: &[u8], registry_size: Option<usize>) {
    let mut new_cur = Cursor::new(bytes);
    let mut old_cur = Cursor::new(bytes);
    let new = PalettedContainer::<S>::read_with_registry_size(&mut new_cur, registry_size);
    let old = OldPalettedContainer::<S>::read_with_registry_size(&mut old_cur, registry_size);
    match (new, old) {
        (Ok(new), Ok(old)) => {
            assert_eq!(new_cur.position(), old_cur.position(), "{bytes:?}");
            assert_same(&new, &old, &format!("{bytes:?}"));
            let written = bytes_of(&new);
            let new_again = PalettedContainer::<S>::read_with_registry_size(
                &mut Cursor::new(&written[..]),
                registry_size,
            )
            .unwrap();
            let old_again = OldPalettedContainer::<S>::read_with_registry_size(
                &mut Cursor::new(&written[..]),
                registry_size,
            )
            .unwrap();
            assert_eq!(new_again == new, old_again == old, "{bytes:?}");
        }
        (Err(_), Err(_)) => {}
        (new, old) => panic!(
            "{bytes:?}: new {:?}, old {:?}",
            new.map(|_| ()),
            old.map(|_| ())
        ),
    }
}

fn varint(mut v: u32, out: &mut Vec<u8>) {
    loop {
        if v < 0x80 {
            out.push(v as u8);
            return;
        }
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
}

/// A container's bytes: `sent` bits, the palette entries (none for the
/// global palette), then `longs` longs of pseudo-random data.
fn container_bytes(sent: u8, palette: Option<&[u32]>, longs: usize, seed: u64) -> Vec<u8> {
    let mut bytes = vec![sent];
    match palette {
        Some([single]) if sent == 0 => varint(*single, &mut bytes),
        Some(entries) => {
            varint(entries.len() as u32, &mut bytes);
            for &e in entries {
                varint(e, &mut bytes);
            }
        }
        None => {}
    }
    varint(longs as u32, &mut bytes);
    let mut rng = Lcg(seed);
    for _ in 0..longs {
        bytes.extend(rng.next_u64().to_be_bytes());
    }
    bytes
}

struct Lcg(u64);
impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 ^ (self.0 >> 29)
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next_u64() >> 11) % n
    }
}

#[test]
fn block_state_containers_read_and_write_as_before() {
    let ids = |n: u32| (0..n).map(|i| 1 + i * 7).collect::<Vec<_>>();
    for seed in 0..4 {
        // single value: air, another state, with the right (empty) and a
        // wrong data length
        assert_reads_same::<BlockState>(&container_bytes(0, Some(&[0]), 0, seed), None);
        assert_reads_same::<BlockState>(&container_bytes(0, Some(&[1234]), 0, seed), None);
        assert_reads_same::<BlockState>(&container_bytes(0, Some(&[5]), 3, seed), None);
        // linear (4-bit storage, 256 longs), sent with 1 to 4 bits
        for sent in 1..=4 {
            for n in [1, 2, 5, 16] {
                assert_reads_same::<BlockState>(
                    &container_bytes(sent, Some(&ids(n)), 256, seed),
                    None,
                );
            }
        }
        // linear with a wrong data length
        assert_reads_same::<BlockState>(&container_bytes(4, Some(&ids(3)), 7, seed), None);
        // hashmap, 5..=8 bits
        for sent in 5..=8u8 {
            let longs = 4096usize.div_ceil(64 / sent as usize);
            assert_reads_same::<BlockState>(
                &container_bytes(sent, Some(&ids(1 << (sent - 1))), longs, seed),
                None,
            );
        }
        // global: 15-bit storage whatever is sent; random longs hold
        // indexes past the last state, read as air
        for sent in [9u8, 15, 200] {
            assert_reads_same::<BlockState>(&container_bytes(sent, None, 1024, seed), None);
        }
        assert_reads_same::<BlockState>(&container_bytes(15, None, 0, seed), None);
    }
    // errors: a bad single entry, too many linear entries, truncated input
    assert_reads_same::<BlockState>(&[0, 0xff, 0xff, 0xff, 0x0f, 0], None);
    assert_reads_same::<BlockState>(&container_bytes(4, Some(&ids(17)), 256, 0), None);
    assert_reads_same::<BlockState>(&[0, 1], None);
    assert_reads_same::<BlockState>(&[4u8, 1, 1, 0xff, 0xff, 0x03], None);
    assert_reads_same::<BlockState>(&[], None);
}

#[test]
fn biome_containers_read_and_write_as_before() {
    for seed in 0..4 {
        for registry_size in [None, Some(1), Some(2), Some(3), Some(4), Some(65)] {
            assert_reads_same::<Biome>(&container_bytes(0, Some(&[0]), 0, seed), registry_size);
            assert_reads_same::<Biome>(&container_bytes(0, Some(&[40]), 0, seed), registry_size);
            assert_reads_same::<Biome>(&container_bytes(0, Some(&[3]), 2, seed), registry_size);
            for sent in 1..=3u8 {
                let longs = 64usize.div_ceil(64 / sent as usize);
                let entries = &[1, 2, 3][..(1usize << sent).min(3)];
                assert_reads_same::<Biome>(
                    &container_bytes(sent, Some(entries), longs, seed),
                    registry_size,
                );
            }
            for sent in [4u8, 6, 7, 16, 61, 199] {
                let bits = Biome::storage_bits(sent, registry_size) as usize;
                let longs = if bits == 0 || bits > 64 {
                    0
                } else {
                    64usize.div_ceil(64 / bits)
                };
                assert_reads_same::<Biome>(
                    &container_bytes(sent, None, longs, seed),
                    registry_size,
                );
                assert_reads_same::<Biome>(&container_bytes(sent, None, 0, seed), registry_size);
            }
        }
    }
}

/// Random sets on both containers, from a new container and from read ones,
/// with values drawn from pools of 1, 2, 16, 17, 256 and 300 values (single
/// value, linear, hashmap and global palettes, and the upgrades between
/// them).
fn random_sets_match<S: PalletedContainerKind>(
    value: impl Fn(u32) -> S,
    starts: &[(Vec<u8>, Option<usize>)],
) {
    let pools = [1u32, 2, 16, 17, 256, 300];
    for seed in 0..60u64 {
        let mut rng = Lcg(seed);
        let pool = pools[(seed as usize) % pools.len()];
        let base = rng.below(1000) as u32;
        let start = (seed as usize / pools.len()) % (starts.len() + 1);
        let (mut new, mut old) = if start == 0 {
            (
                PalettedContainer::<S>::new(),
                OldPalettedContainer::<S>::new(),
            )
        } else {
            let (bytes, registry_size) = &starts[start - 1];
            (
                PalettedContainer::<S>::read_with_registry_size(
                    &mut Cursor::new(&bytes[..]),
                    *registry_size,
                )
                .unwrap(),
                OldPalettedContainer::<S>::read_with_registry_size(
                    &mut Cursor::new(&bytes[..]),
                    *registry_size,
                )
                .unwrap(),
            )
        };
        assert_same(&new, &old, "start");
        let ops = 1 + rng.below(2000) as usize;
        for op in 0..ops {
            let index = rng.below(S::size() as u64) as usize;
            // mostly the same value at first, so single values stay single
            // for a while
            let v = if op < 64 && rng.below(4) != 0 {
                value(base)
            } else {
                value(base + rng.below(pool as u64) as u32)
            };
            match rng.below(3) {
                0 => {
                    new.set_at_index(index, v);
                    old.set_at_index(index, v);
                }
                1 => {
                    assert_eq!(
                        new.get_and_set(new.pos_from_index(index), v),
                        old.get_and_set(old.pos_from_index(index), v),
                        "seed {seed} op {op}"
                    );
                }
                _ => {
                    new.set(new.pos_from_index(index), v);
                    old.set(old.pos_from_index(index), v);
                }
            }
            assert_eq!(
                new.get_at_index(index),
                old.get_at_index(index),
                "seed {seed} op {op}"
            );
            if op % 97 == 0 {
                assert_same(&new, &old, &format!("seed {seed} op {op}"));
                assert_eq!(new.clone() == new, old.clone() == old);
            }
        }
        assert_same(&new, &old, &format!("seed {seed} end"));
    }
}

#[test]
fn random_block_state_sets_match_the_old_container() {
    let state = |id: u32| BlockState::try_from(id % (BlockState::MAX_STATE as u32 + 1)).unwrap();
    random_sets_match(
        state,
        &[
            (container_bytes(0, Some(&[1]), 0, 0), None),
            (container_bytes(4, Some(&[1, 8, 15]), 256, 1), None),
            (container_bytes(15, None, 1024, 2), None),
        ],
    );
}

#[test]
fn random_biome_sets_match_the_old_container() {
    random_sets_match(
        // below 16: a global biome palette made by a resize without the
        // registry size has 4 bits (Biome::storage_bits(4, None)). The old
        // container kept only the low 4 bits of a larger id (BitStorage's
        // debug assertion); this one widens its storage. See
        // `biome_ids_past_the_storage_bits_are_kept`.
        |id: u32| Biome::from(id % 16),
        &[
            (container_bytes(0, Some(&[3]), 0, 0), None),
            (container_bytes(0, Some(&[3]), 0, 0), Some(65)),
            (container_bytes(2, Some(&[1, 2]), 2, 1), None),
        ],
    );
}

/// Every cell of a biome container set to `ids` in turn reads back the id it
/// was set to, at every step.
fn assert_biome_sets_are_kept(mut container: PalettedContainer<Biome>, ids: &[u32], what: &str) {
    let mut want: Vec<Biome> = (0..64).map(|i| container.get_at_index(i)).collect();
    for (step, &id) in ids.iter().enumerate() {
        let index = (step * 7) % 64;
        let previous = container.get_and_set(container.pos_from_index(index), Biome::from(id));
        assert_eq!(previous, want[index], "{what}: step {step}");
        want[index] = Biome::from(id);
        let got: Vec<Biome> = (0..64).map(|i| container.get_at_index(i)).collect();
        assert_eq!(got, want, "{what}: after biome {id} at step {step}");
    }
    // and it reads back from its own bytes
    let bytes = bytes_of(&container);
    let read = PalettedContainer::<Biome>::read(&mut Cursor::new(&bytes[..])).unwrap();
    let got: Vec<Biome> = (0..64).map(|i| read.get_at_index(i)).collect();
    assert_eq!(got, want, "{what}: read back");
}

/// A biome container that outgrows its linear palette (8 biomes) becomes a
/// global one of 4 bits, since the registry's size isn't known there.
/// Vanilla 1.21.4 has 65 biomes: an id of 16 or more was stored as its low 4
/// bits, another biome.
#[test]
fn biome_ids_past_the_storage_bits_are_kept() {
    // out of a single value, through the linear palette, into the global one
    let ids: Vec<u32> = (0..=60u32).rev().chain([64, 200, 16, 15, 0]).collect();
    assert_biome_sets_are_kept(PalettedContainer::new(), &ids, "new");
    let ids: Vec<u32> = (0..64u32).map(|i| i * 3).collect();
    assert_biome_sets_are_kept(PalettedContainer::new(), &ids, "new, growing ids");

    // a full linear palette (biome 0 and 7 large ids), then one more
    let large = [40u32, 41, 42, 43, 44, 45, 46];
    let mut linear = PalettedContainer::<Biome>::new();
    for (i, id) in large.into_iter().enumerate() {
        linear.set_at_index(i, Biome::from(id));
    }
    assert_eq!(linear.palette_kind(), PaletteKind::Linear);
    assert_eq!(linear.bits_per_entry(), 3);
    linear.set_at_index(63, Biome::from(47));
    assert_eq!(linear.palette_kind(), PaletteKind::Global);
    assert_eq!(linear.bits_per_entry(), 6);
    for (i, id) in large.into_iter().enumerate() {
        assert_eq!(linear.get_at_index(i), Biome::from(id));
    }
    assert_eq!(linear.get_at_index(63), Biome::from(47));
    assert_eq!(linear.get_at_index(62), Biome::from(0));

    // a global container read with the bits that were sent (no registry
    // size), then set to an id past them
    let sent = container_bytes(4, None, 4, 3);
    let read = PalettedContainer::<Biome>::read(&mut Cursor::new(&sent[..])).unwrap();
    assert_eq!(
        (read.palette_kind(), read.bits_per_entry()),
        (PaletteKind::Global, 4)
    );
    assert_biome_sets_are_kept(read, &[16, 64, 3, 255, 4096, u32::MAX], "read with 4 bits");

    // a global container of a registry of one biome has no bits at all: the
    // old container dropped every write to it
    let sent = container_bytes(16, None, 0, 2);
    let read =
        PalettedContainer::<Biome>::read_with_registry_size(&mut Cursor::new(&sent[..]), Some(1))
            .unwrap();
    assert_eq!(
        (read.palette_kind(), read.bits_per_entry()),
        (PaletteKind::Global, 0)
    );
    assert_biome_sets_are_kept(read, &[1, 0, 5, 64], "read without bits");

    // a container read with the registry's size has its bits from the start
    let sent = container_bytes(7, None, 8, 5);
    let read =
        PalettedContainer::<Biome>::read_with_registry_size(&mut Cursor::new(&sent[..]), Some(65))
            .unwrap();
    assert_eq!(read.bits_per_entry(), 7);
    let mut same_bits = read.clone();
    same_bits.set_at_index(0, Biome::from(64));
    assert_eq!(same_bits.bits_per_entry(), 7);
    assert_biome_sets_are_kept(read, &[64, 0, 127], "read with the registry size");
}

/// Block states never widen: the global palette has the bits of the last
/// state from the start.
#[test]
fn the_global_block_state_storage_keeps_its_15_bits() {
    let mut states = PalettedContainer::<BlockState>::new();
    for i in 0..4096usize {
        let id = (i as u32 * 7) % (BlockState::MAX_STATE as u32 + 1);
        states.set_at_index(i, BlockState::try_from(id).unwrap());
    }
    assert_eq!(states.palette_kind(), PaletteKind::Global);
    assert_eq!(states.bits_per_entry(), 15);
    states.set_at_index(
        0,
        BlockState::try_from(BlockState::MAX_STATE as u32).unwrap(),
    );
    assert_eq!(states.bits_per_entry(), 15);
    for i in 1..4096usize {
        let id = (i as u32 * 7) % (BlockState::MAX_STATE as u32 + 1);
        assert_eq!(states.get_at_index(i), BlockState::try_from(id).unwrap());
    }
}

#[test]
fn single_value_sets_upgrade_as_before() {
    // a set of the same value keeps a single value; a different one upgrades
    // to a linear palette, as the old container
    let mut new = PalettedContainer::<BlockState>::new();
    let mut old = OldPalettedContainer::<BlockState>::new();
    new.set_at_index(7, BlockState::AIR);
    old.set_at_index(7, BlockState::AIR);
    assert_same(&new, &old, "same value");
    assert_eq!(bytes_of(&new), [0, 0, 0]);
    let stone = BlockState::try_from(1u32).unwrap();
    assert_eq!(
        new.get_and_set(new.pos_from_index(4095), stone),
        BlockState::AIR
    );
    assert_eq!(
        old.get_and_set(old.pos_from_index(4095), stone),
        BlockState::AIR
    );
    assert_same(&new, &old, "upgraded");
    assert_eq!(bytes_of(&new)[..4], [4, 2, 0, 1]);
    // and setting the first value back everywhere doesn't go back to a single
    // value
    for i in 0..4096 {
        new.set_at_index(i, BlockState::AIR);
        old.set_at_index(i, BlockState::AIR);
    }
    assert_same(&new, &old, "all air again");
    assert_eq!(bytes_of(&new)[0], 4);
}

#[test]
#[should_panic]
fn single_value_get_past_the_end_panics() {
    PalettedContainer::<BlockState>::new().get_at_index(4096);
}

/// As before, a set of the single value past the end is ignored (the
/// zero-bit storage doesn't check the index), and get_and_set returns the
/// value.
#[test]
fn single_value_set_of_the_same_value_past_the_end_is_ignored() {
    let mut new = PalettedContainer::<BlockState>::new();
    let mut old = OldPalettedContainer::<BlockState>::new();
    new.set_at_index(4096, BlockState::AIR);
    old.set_at_index(4096, BlockState::AIR);
    // y = 16 is index 4096
    let past = ChunkSectionBlockPos::new(0, 16, 0);
    assert_eq!(new.get_and_set(past, BlockState::AIR), BlockState::AIR);
    assert_eq!(old.get_and_set(past, BlockState::AIR), BlockState::AIR);
    assert_same(&new, &old, "past the end");
}

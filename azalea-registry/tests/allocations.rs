//! Heap allocations of the tags and of the conversions between registry
//! values and their names.
//!
//! This is its own test binary because it replaces the global allocator.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    io::Cursor,
};

use azalea_registry::{
    DataRegistryKey,
    builtin::{BlockKind, ItemKind},
    data::EnchantmentKey,
    identifier::Identifier,
    tags,
};
use simdnbt::{FromNbtTag, ToNbtTag};

struct Counting;
thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}
fn count() {
    // a thread that is being torn down allocates without its thread locals
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// How many times `f` allocated on this thread, and what it returned.
fn allocations<T>(f: impl FnOnce() -> T) -> (usize, T) {
    let before = ALLOCATIONS.get();
    let value = f();
    (ALLOCATIONS.get() - before, value)
}

/// The NBT string tag of `string`, as it is on the wire.
fn string_tag_bytes(string: &str) -> Vec<u8> {
    let mut bytes = vec![8];
    bytes.extend((string.len() as u16).to_be_bytes());
    bytes.extend(string.as_bytes());
    bytes
}

#[test]
fn generated_tags_need_no_heap() {
    let (count, found) = allocations(|| {
        // a tag that's searched linearly, one that's binary searched, and one
        // of each other registry
        tags::blocks::FENCES.contains(&BlockKind::OakFence) as usize
            + tags::blocks::MINEABLE_PICKAXE.contains(&BlockKind::Stone) as usize
            + tags::items::SWORDS.contains(&ItemKind::DiamondSword) as usize
            + tags::fluids::WATER.len()
            + tags::entities::BOAT.len()
    });
    assert!(found > 3);
    assert_eq!(count, 0);

    // a clone still borrows the static entries
    let (count, clone) = allocations(|| tags::blocks::MINEABLE_PICKAXE.clone());
    assert_eq!(count, 0);
    // and the `Vec` that they're collected into is the only copy of them
    let (count, entries) = allocations(|| clone.into_iter().collect::<Vec<_>>());
    assert_eq!(entries, &tags::blocks::MINEABLE_PICKAXE[..]);
    assert_eq!(count, 1);
}

#[test]
fn builtin_names_are_parsed_and_written_without_a_copy() {
    for name in ["minecraft:stone", "stone", ":stone", "other:stone", "nope"] {
        let (count, parsed) = allocations(|| name.parse::<BlockKind>());
        assert_eq!(
            parsed.is_ok(),
            name.ends_with("stone") && !name.starts_with("other")
        );
        assert_eq!(count, 0, "{name:?}");
    }

    let bytes = string_tag_bytes("minecraft:stone");
    let tag = simdnbt::borrow::read_tag(&mut Cursor::new(&bytes[..])).unwrap();
    let (count, read) = allocations(|| BlockKind::from_nbt_tag(tag.as_tag()));
    assert_eq!(read, Some(BlockKind::Stone));
    assert_eq!(count, 0);

    // the string that the tag owns is the only allocation
    let (count, tag) = allocations(|| BlockKind::Stone.to_nbt_tag());
    assert_eq!(count, 1);
    drop(tag);
}

#[cfg(feature = "serde")]
#[test]
fn names_are_serialized_without_a_copy() {
    let mut out = Vec::with_capacity(64);
    let (count, ()) = allocations(|| serde_json::to_writer(&mut out, &BlockKind::Stone).unwrap());
    assert_eq!(out, b"\"minecraft:stone\"");
    assert_eq!(count, 0);

    for name in ["minecraft:stone", "stone"] {
        let ident = Identifier::new(name);
        out.clear();
        let (count, ()) = allocations(|| serde_json::to_writer(&mut out, &ident).unwrap());
        assert_eq!(out, b"\"minecraft:stone\"");
        assert_eq!(count, 0, "{name:?}");
    }
}

#[test]
fn identifier_with_a_namespace_is_not_formatted_into_nbt() {
    let ident = Identifier::new("minecraft:stone");
    let (count, tag) = allocations(|| ident.to_nbt_tag());
    // the tag is given the identifier's own string. simdnbt either keeps
    // that or copies it, but it isn't formatted into a new one first.
    assert!(count <= 1, "{count}");
    drop(tag);
}

#[test]
fn data_registry_keys_keep_or_skip_the_identifier() {
    // a known key is read without an identifier
    let bytes = string_tag_bytes("minecraft:sharpness");
    let tag = simdnbt::borrow::read_tag(&mut Cursor::new(&bytes[..])).unwrap();
    let (count, key) = allocations(|| EnchantmentKey::from_nbt_tag(tag.as_tag()));
    assert_eq!(key, Some(EnchantmentKey::Sharpness));
    assert_eq!(count, 0);

    // and one that isn't known owns the only identifier that was made for it
    let bytes = string_tag_bytes("other:thing");
    let tag = simdnbt::borrow::read_tag(&mut Cursor::new(&bytes[..])).unwrap();
    let (count, key) = allocations(|| EnchantmentKey::from_nbt_tag(tag.as_tag()));
    assert_eq!(count, 1);
    let key = key.unwrap();

    let (count, ident) = allocations(|| DataRegistryKey::into_ident(key));
    assert_eq!(ident, Identifier::new("other:thing"));
    assert_eq!(count, 0);
    let (count, key) = allocations(|| EnchantmentKey::from(ident));
    assert!(matches!(key, EnchantmentKey::Other(_)));
    assert_eq!(count, 0);
}

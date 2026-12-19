//! `ItemStack::with_component` drops the component value it replaces (the
//! values are `ManuallyDrop` unions, so the map can't drop them itself).
//! Ported from the item component part of upstream azalea PR #403.
//!
//! The same goes for every other way that a component value goes away, for
//! the components that the union keeps inline and for the ones that it boxes.
//! Also here: what cloning, writing and comparing stacks allocates.
//!
//! Its own test binary: the global allocator below counts the live bytes and
//! the allocations of each thread, so only the test's own allocations show.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use azalea_buf::AzBuf;
use azalea_inventory::{
    ItemStack, ItemStackData, Menu, Player,
    components::{
        AttributeModifiers, BundleContents, CustomName, Damage, Enchantments, Lore, MapId,
        MaxDamage, RepairCost, Trim, Unbreakable,
    },
};
use azalea_registry::{DataRegistry, builtin::ItemKind, data::Enchantment};

mod common;

struct PerThread;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn add(n: isize) {
    // try_with: the thread-local may be gone while the thread exits
    let _ = LIVE.try_with(|l| l.set(l.get() + n));
}

unsafe impl GlobalAlloc for PerThread {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            add(layout.size() as isize);
            let _ = ALLOCATIONS.try_with(|a| a.set(a.get() + 1));
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        add(-(layout.size() as isize));
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: PerThread = PerThread;

fn live() -> isize {
    LIVE.with(|l| l.get())
}

/// How many allocations this thread has made (a `realloc` is one too).
fn allocations() -> usize {
    ALLOCATIONS.with(|a| a.get())
}

fn encode(stack: &ItemStack) -> Vec<u8> {
    let mut buf = Vec::new();
    stack.azalea_write(&mut buf).unwrap();
    buf
}

fn decode(bytes: &[u8]) -> Result<ItemStack, azalea_buf::BufReadError> {
    ItemStack::azalea_read(&mut std::io::Cursor::new(bytes))
}

/// A stack with components that are written without NBT.
fn sword() -> ItemStack {
    let mut enchantments = Enchantments::new();
    enchantments.levels.insert(Enchantment::new_raw(3), 5);
    enchantments.levels.insert(Enchantment::new_raw(9), 2);
    enchantments.levels.insert(Enchantment::new_raw(20), 1);
    ItemStack::new(ItemKind::DiamondSword, 1)
        .with_component(Damage { amount: 12 })
        .with_component(enchantments)
        .with_component(RepairCost { cost: 3 })
        .with_component(Unbreakable::new())
        .with_component(MaxDamage { amount: 2000 })
        .with_component(AttributeModifiers::new())
}

#[test]
fn replaced_component_is_dropped() {
    let name = |i: usize| CustomName {
        name: format!("a name long enough to need its own allocation {i}").into(),
    };
    // warm up anything allocated once (lazy statics and the like)
    drop(
        ItemStack::from(ItemKind::Stone)
            .with_component::<CustomName>(name(0))
            .with_component::<CustomName>(name(1)),
    );

    let before = live();
    let mut stack = ItemStack::from(ItemKind::Stone);
    for i in 0..1000 {
        stack = stack.with_component::<CustomName>(name(i));
    }
    // the last value is still held
    assert!(stack.get_component::<CustomName>().is_some());
    // removing it (None) drops it too
    stack = stack.with_component::<CustomName>(None);
    drop(stack);
    assert_eq!(
        live() - before,
        0,
        "live bytes left after the stack was dropped"
    );
}

/// Every way that a stack with a value of every component (the boxed ones
/// too) lets go of its values: replaced, removed, copied for a clone that
/// changes, read from the network, and dropped with the last stack that
/// shares them.
fn use_every_component() {
    let stack = common::every_component();
    assert_eq!(
        stack.component_patch().iter().count(),
        common::component_kind_count()
    );

    // a clone shares the values, and gets its own when it changes: the
    // replaced ones are dropped, the original's stay
    let changed = common::with_other_values(stack.clone());
    assert_ne!(changed, stack);
    assert_eq!(stack, common::every_component());

    // removed values, in a patch that's shared and in one that isn't
    let removed = changed
        .clone()
        .with_component::<Trim>(None)
        .with_component::<Lore>(None)
        .with_component::<Damage>(None);
    assert!(removed.component_patch().is_removed::<Trim>());
    assert!(changed.component_patch().has::<Trim>());
    let changed = changed.with_component::<CustomName>(None);
    assert!(changed.component_patch().is_removed::<CustomName>());

    // values from the network, and the copy that a changed clone of them is
    let decoded = decode(&encode(&stack)).unwrap();
    assert_eq!(decoded, stack);
    let decoded_changed = common::with_other_values(decoded.clone());
    assert_ne!(decoded_changed, decoded);

    // the original goes first, so its clones are the ones that free the
    // values they still share
    drop(stack);
    drop(decoded);
    assert!(removed.component_patch().has::<Enchantments>());
}

#[test]
fn every_component_is_dropped() {
    // warm up anything allocated once (lazy statics and the like)
    use_every_component();

    let before = live();
    let stack = common::every_component();
    assert!(live() > before);
    drop(stack);
    assert_eq!(live() - before, 0, "live bytes left after one stack");

    use_every_component();
    assert_eq!(live() - before, 0, "live bytes left after every use");
}

/// A patch that can't be read to its end drops the components that were
/// read before the bad one.
#[test]
fn a_failed_read_drops_what_it_read() {
    let bytes = encode(&common::every_component());
    // warm up, the error path too
    assert!(decode(&bytes).is_ok());
    assert!(decode(&bytes[..bytes.len() / 2]).is_err());

    let before = live();
    let mut failed = 0;
    for len in 0..bytes.len() {
        // a shorter input is a stack that ends early
        if decode(&bytes[..len]).is_err() {
            failed += 1;
        }
    }
    // all but the few lengths that happen to be a whole stack
    assert!(failed > bytes.len() / 2, "{failed} of {}", bytes.len());
    assert_eq!(live() - before, 0, "live bytes left after failed reads");
}

#[test]
fn a_clone_shares_its_components_until_it_changes() {
    let stack = common::every_component();
    let bytes = encode(&stack);
    let kinds = |stack: &ItemStack| {
        let patch = stack.component_patch();
        patch.iter().map(|(kind, _)| kind).collect::<Vec<_>>()
    };

    let before = allocations();
    let clone = stack.clone();
    assert_eq!(allocations() - before, 0, "allocations of a clone");
    assert_eq!(clone, stack);

    // the changed clone has its own values, in the same order
    let changed = clone.with_component(Damage { amount: 99 });
    assert_eq!(changed.get_component::<Damage>().unwrap().amount, 99);
    assert_eq!(stack.get_component::<Damage>().unwrap().amount, 12);
    assert_ne!(changed, stack);
    assert_eq!(kinds(&changed), kinds(&stack));
    assert_eq!(encode(&stack), bytes);
    assert_eq!(encode(&changed).len(), bytes.len());

    // split() is a clone with another count
    let mut pile = ItemStack::new(ItemKind::Arrow, 10).with_component(CustomName {
        name: "an arrow with a name".into(),
    });
    let before = allocations();
    let taken = pile.split(4);
    assert_eq!(allocations() - before, 0, "allocations of a split");
    assert_eq!((taken.count(), pile.count()), (4, 6));
    assert_eq!(taken.component_patch(), pile.component_patch());
}

/// Taking an entry out of a patch that's shared with a clone leaves the
/// clone's as it was (`set_component` with the default of the item's kind
/// takes the entry out).
#[test]
fn a_shared_patch_keeps_the_entry_that_its_clone_takes_out() {
    let contents = || BundleContents {
        items: vec![ItemStack::new(ItemKind::Stone, 1)],
    };
    let fresh = ItemStackData::new(ItemKind::Bundle, 1);

    // the only entry of the patch
    let mut bundle = fresh.clone();
    bundle.set_component(contents());
    let shared = bundle.clone();
    bundle.set_component(BundleContents { items: vec![] });
    assert_eq!(bundle, fresh);
    assert_eq!(
        shared
            .get_component::<BundleContents>()
            .unwrap()
            .items
            .len(),
        1
    );
    assert!(shared.component_patch.has::<BundleContents>());

    // one of two entries
    let mut bundle = fresh.clone();
    bundle.set_component(MapId { id: 3 });
    bundle.set_component(contents());
    let shared = bundle.clone();
    bundle.set_component(BundleContents { items: vec![] });
    assert!(
        bundle
            .component_patch
            .get_entry::<BundleContents>()
            .is_none()
    );
    assert_eq!(bundle.component_patch.get::<MapId>().unwrap().id, 3);
    assert!(shared.component_patch.has::<BundleContents>());
    assert_ne!(bundle, shared);

    // taking out what isn't there changes nothing, shared or not
    let mut other = shared.clone();
    other.set_component(BundleContents { items: vec![] });
    other.set_component(BundleContents { items: vec![] });
    assert_eq!(other, bundle);
}

#[test]
fn a_stack_without_components_does_not_allocate() {
    let mut buf = Vec::with_capacity(64);
    // warm up
    ItemStack::new(ItemKind::Stone, 3)
        .azalea_write(&mut buf)
        .unwrap();
    buf.clear();

    let before = allocations();
    let mut stack = ItemStack::new(ItemKind::Stone, 3);
    let clone = stack.clone();
    let taken = stack.split(1);
    assert_eq!(clone.count() - taken.count(), stack.count());
    stack.azalea_write(&mut buf).unwrap();
    let read = decode(&buf).unwrap();
    assert_eq!(read, stack);
    assert_eq!(allocations() - before, 0);

    // and a patch whose only entry was taken out holds nothing either
    let before = live();
    let mut bundle = ItemStackData::new(ItemKind::Bundle, 1);
    bundle.set_component(BundleContents {
        items: vec![ItemStack::new(ItemKind::Stone, 1)],
    });
    assert!(live() > before);
    bundle.set_component(BundleContents { items: vec![] });
    assert_eq!(live() - before, 0);
    drop(bundle);
}

/// The components are written straight into the buffer, without a buffer
/// of their own in between.
#[test]
fn writing_components_does_not_allocate() {
    let stack = sword();
    let mut buf = Vec::with_capacity(256);
    // warm up
    stack.azalea_write(&mut buf).unwrap();
    let expected = buf.clone();
    buf.clear();

    let before = allocations();
    stack.azalea_write(&mut buf).unwrap();
    assert_eq!(allocations() - before, 0);
    assert_eq!(buf, expected);
}

/// What a click does to find the slots that it changed: a copy of the menu
/// from before, compared slot by slot with the menu after.
#[test]
fn copying_and_comparing_a_menu_does_not_allocate() {
    let mut player = Player::default();
    for slot in player.inventory.iter_mut() {
        *slot = sword();
    }
    let mut menu = Menu::Player(player);

    let before = allocations();
    let old_menu = menu.clone();
    let changed = old_menu
        .slots_iter()
        .zip(menu.slots_iter())
        .filter(|(old, new)| old != new)
        .count();
    assert_eq!(allocations() - before, 0);
    assert_eq!(changed, 0);

    *menu.slot_mut(10).unwrap() = ItemStack::Empty;
    let changed = old_menu
        .slots_iter()
        .zip(menu.slots_iter())
        .enumerate()
        .filter(|(_, (old, new))| old != new)
        .map(|(slot, _)| slot)
        .collect::<Vec<_>>();
    assert_eq!(changed, [10]);
}

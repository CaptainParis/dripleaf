//! `ItemStack::with_component` drops the component value it replaces (the
//! values are `ManuallyDrop` unions, so the map can't drop them itself).
//! Ported from the item component part of upstream azalea PR #403.
//!
//! Its own test binary: the global allocator below counts the live bytes of
//! each thread, so only the test's own allocations show.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use azalea_inventory::{ItemStack, components::CustomName};
use azalea_registry::builtin::ItemKind;

struct PerThread;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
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

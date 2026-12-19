//! `get` reads a table that is built into the binary, so it allocates
//! nothing, not even on its first call.
//!
//! This is its own test binary because of the counting allocator.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

struct Counting;
thread_local! {
    /// Bytes allocated on this thread.
    static BYTES: Cell<usize> = const { Cell::new(0) };
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // `try_with`: a thread can allocate while its locals are destroyed
        let _ = BYTES.try_with(|b| b.set(b.get() + l.size()));
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;

#[test]
fn get_allocates_nothing() {
    let before = BYTES.get();
    // the first lookup in this process, then a miss
    let found = azalea_language::get("translation.test.none");
    let missing = azalea_language::get("translation.test.undefined");
    let allocated = BYTES.get() - before;

    assert_eq!(found, Some("Hello, world!"));
    assert_eq!(missing, None);
    assert_eq!(allocated, 0);
}

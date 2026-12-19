//! Allocation counts of components and of rendering them.
//!
//! - A component with no style allocates nothing for one.
//! - `to_ansi` and `to_html` allocate only their output. They used to clone a
//!   `Style`, with its insertion string and its click and hover events, for
//!   every component.
//!
//! This is its own test binary because of the counting allocator.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use azalea_chat::FormattedText;
use serde::Deserialize;

struct Counting;
thread_local! {
    /// Allocations made on this thread, and their bytes.
    static CALLS: Cell<usize> = const { Cell::new(0) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // `try_with`: a thread can allocate while its locals are destroyed
        let _ = CALLS.try_with(|c| c.set(c.get() + 1));
        let _ = BYTES.try_with(|b| b.set(b.get() + l.size()));
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;

/// The allocations `f` makes on this thread, as calls and bytes, and what it
/// returns. A `realloc` counts as an allocation of the new size.
fn allocations<T>(f: impl FnOnce() -> T) -> (usize, usize, T) {
    let (calls, bytes) = (CALLS.get(), BYTES.get());
    let value = f();
    (CALLS.get() - calls, BYTES.get() - bytes, value)
}

#[test]
fn a_component_with_no_style_allocates_none() {
    // only the text
    let (calls, bytes, text) = allocations(|| FormattedText::from("hi"));
    assert_eq!((calls, bytes), (1, 2));
    drop(text);

    let json = serde_json::json!({"text": "a", "extra": vec!["b"; 100]});
    let tree = FormattedText::deserialize(&json).unwrap();
    // 101 texts and the list of siblings. With a style for each component
    // this was 203.
    let (calls, _, copy) = allocations(|| tree.clone());
    assert_eq!(calls, 102);
    assert_eq!(copy, tree);
}

/// 151 components of literal text. 101 of them have a style, and 51 of
/// those have an insertion string and a hover event.
fn styled_tree() -> FormattedText {
    let child = serde_json::json!({
        "text": "child ",
        "bold": true,
        "insertion": "an insertion string that is longer than a few bytes",
        "clickEvent": {"action": "suggest_command", "value": "/tell someone something"},
        "hoverEvent": {
            "action": "show_text",
            "contents": {"text": "hover", "extra": ["a", "b", "c"]}
        },
        "extra": [{"text": "grandchild ", "italic": true}, "plain "]
    });
    let json = serde_json::json!({
        "text": "root ",
        "color": "red",
        "insertion": "the insertion of the root",
        "hoverEvent": {
            "action": "show_text",
            "contents": {"text": "root hover", "extra": ["a", "b", "c"]}
        },
        "extra": vec![child; 50]
    });
    FormattedText::deserialize(&json).unwrap()
}

#[test]
fn rendering_allocates_only_its_output() {
    let tree = styled_tree();
    // the first render sets up the default style
    let _ = tree.to_ansi();

    for render in [FormattedText::to_ansi, FormattedText::to_html] {
        let (calls, bytes, output) = allocations(|| render(&tree));
        assert!(output.len() > 2000, "{}", output.len());
        // The output is one `String` that doubles as it grows. With a
        // `Style` cloned for every component, `to_ansi` made 2140
        // allocations here and `to_html` 3443.
        let doublings = output.len().ilog2() as usize + 2;
        assert!(calls <= doublings, "{calls} allocations");
        assert!(bytes <= 4 * output.len(), "{bytes} bytes allocated");
    }
}

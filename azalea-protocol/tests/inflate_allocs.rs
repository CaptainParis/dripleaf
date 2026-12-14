//! Inflating a compressed frame allocates only its output once the thread has
//! inflated a frame before. The inflate state is reused, not built per frame.
//! A fresh `ZlibDecoder` per frame allocated the zlib state and a 32 KiB read
//! buffer for every frame, on the thread that reads the connection.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    io::{Cursor, Read},
};

use azalea_buf::AzBufVar;
use azalea_protocol::read::compression_decoder;

struct Counting;

thread_local! {
    // const-initialized, so reading it never allocates
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|a| a.set(a.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|a| a.set(a.get() + 1));
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = ALLOCS.try_with(|a| a.set(a.get() + 1));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn frame(data: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    (data.len() as u32).azalea_write_var(&mut v).unwrap();
    flate2::bufread::ZlibEncoder::new(data, flate2::Compression::default())
        .read_to_end(&mut v)
        .unwrap();
    v
}

fn allocs_of(f: impl FnOnce()) -> usize {
    let before = ALLOCS.with(Cell::get);
    f();
    ALLOCS.with(Cell::get) - before
}

#[test]
fn a_compressed_frame_allocates_only_its_output() {
    // chunk-like (compressible, 20 KB) and small (just over the threshold)
    let big: Vec<u8> = (0..20_000u32).map(|i| (i % 7 + i / 1000) as u8).collect();
    let small: Vec<u8> = (0..300u32).map(|i| (i * 31 % 251) as u8).collect();
    let frames = [frame(&big), frame(&small)];

    // the first frame on this thread may build the reusable state
    let _ = compression_decoder(&mut Cursor::new(&frames[0][..]), 256).unwrap();

    for (f, data) in frames.iter().zip([&big, &small]) {
        let mut out = None;
        let n = allocs_of(|| out = Some(compression_decoder(&mut Cursor::new(&f[..]), 256)));
        assert_eq!(&*out.unwrap().unwrap(), &data[..]);
        assert_eq!(n, 1, "allocations to inflate a {} byte frame", data.len());
    }
}
